//! Who's calling. Every endpoint except `/health`, `/health/db` and `/status` needs
//! `Authorization: Bearer <token>`, and the token says who the caller is:
//!
//! | Token              | Caller                                  | May                                     |
//! |--------------------|-----------------------------------------|-----------------------------------------|
//! | `APP_TOKEN`        | the web apps (Payments, Transfers, Accounts, Money ...) | accounts, instructions, quotes, cancel, `/summary`, `/audit` |
//! | `SETTLEMENT_TOKEN` | the Settlement app                      | `/settlement/...`, read instructions, record bank results (completed / failed) |
//!
//! So a bank result can only come from the Settlement app, and nothing else that can
//! reach the Broker can create, cancel or settle anything without a token.
//!
//! A change also needs the person signed in to the component that sent it, for the audit
//! log (see `audit.rs`). The components send Identity's token for them
//! (`X-Identity-Token`, checked with `IDENTITY_PUBLIC_KEY`): the name comes from the
//! token, so a component can't act for anyone but who is signed in to it, and Identity has
//! already checked they're active. Nothing else names a person: the Broker keeps no users
//! of its own, and the old `X-Acting-User` header is refused (400).
//!
//! The token also carries the person's role, which decides what they see ([`Scope`]): an
//! admin sees and may act on everything; a user only their own accounts, and the
//! instructions they submitted or that touch their accounts. A web app must name a person
//! for every account and instruction call, reads included. The Settlement app works for
//! the Bank as a whole and sees everything.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use common::{identity_token, server::bearer_token, users::Role};

use crate::{AppState, Keys, error::AppError};

/// The header the components sent before identity tokens: refused now, so a component
/// still sending it is noticed rather than its changes going unattributed.
const OLD_ACTING_USER_HEADER: &str = "x-acting-user";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// A web app, with `APP_TOKEN`.
    App,
    /// The Settlement app, with `SETTLEMENT_TOKEN`.
    Settlement,
}

impl Caller {
    /// Who holds `token`, if anyone.
    fn from_token(keys: &Keys, token: &str) -> Option<Self> {
        // Check both, always, so the time taken doesn't say which one it nearly was.
        let app = keys.app_token.accepts(token.as_bytes());
        let settlement = keys.settlement_token.accepts(token.as_bytes());
        match (app, settlement) {
            (true, _) => Some(Self::App),
            (_, true) => Some(Self::Settlement),
            _ => None,
        }
    }

    /// How the audit log names this caller.
    pub fn via(self) -> &'static str {
        match self {
            Self::App => "web apps",
            Self::Settlement => "settlement",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::App => "the web apps",
            Self::Settlement => "the Settlement app",
        }
    }

    /// 403 unless the caller is `wanted`; `what` finishes "only ... may ...".
    pub fn require(self, wanted: Caller, what: &str) -> Result<(), AppError> {
        if self == wanted {
            Ok(())
        } else {
            tracing::warn!(caller = ?self, "refused: only {} may {what}", wanted.name());
            Err(AppError::Forbidden(format!(
                "only {} may {what}",
                wanted.name()
            )))
        }
    }
}

/// Who is behind a request: the caller (from its token) and the person signed in to it
/// (from Identity's token), or a service acting for no one in particular.
#[derive(Debug, Clone)]
pub struct Actor {
    pub caller: Caller,
    user: Option<Arc<str>>,
    /// The person's role, from Identity's token (None for a service).
    role: Option<Role>,
}

/// What a request may see and act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Everything: an admin, or the Settlement app.
    All,
    /// Only what belongs to this person: their own accounts, and the instructions they
    /// submitted or that touch their accounts.
    Own(Arc<str>),
}

impl Scope {
    /// The person to filter by, as a bound SQL parameter: NULL means everything.
    pub fn owner(&self) -> Option<&str> {
        match self {
            Self::All => None,
            Self::Own(user) => Some(user),
        }
    }
}

impl Actor {
    /// A service acting on its own, for no one in particular (the Settlement app
    /// re-sealing account numbers, or recording the correspondent's results). Logged
    /// under `name`.
    pub fn service(caller: Caller, name: &str) -> Self {
        Self {
            caller,
            user: Some(name.into()),
            role: None,
        }
    }

    /// Whether the person is an admin.
    pub fn is_admin(&self) -> bool {
        self.role == Some(Role::Admin)
    }

    /// What this request may see: the Settlement app and admins everything, a user their
    /// own. A web app must name the person (400 without one), even to read.
    pub fn scope(&self) -> Result<Scope, AppError> {
        match self.caller {
            Caller::Settlement => Ok(Scope::All),
            Caller::App => {
                let user = self.user()?;
                Ok(if self.is_admin() {
                    Scope::All
                } else {
                    Scope::Own(user.into())
                })
            }
        }
    }

    /// 403 unless the person is an admin; `what` finishes "only admins may ...".
    pub fn require_admin(&self, what: &str) -> Result<(), AppError> {
        self.user()?;
        if self.is_admin() {
            Ok(())
        } else {
            tracing::warn!("refused: only admins may {what}");
            Err(AppError::Forbidden(format!("only admins may {what}")))
        }
    }

    /// Whether the call named a person.
    pub fn is_named(&self) -> bool {
        self.user.is_some()
    }

    /// The person, which every change needs (400 without one).
    pub fn user(&self) -> Result<&str, AppError> {
        self.user.as_deref().ok_or_else(|| {
            AppError::BadRequest(format!(
                "a change needs the signed-in person's identity token ({})",
                identity_token::HEADER
            ))
        })
    }
}

/// Identify the caller (401 without a known token) and hand it to the handler as an
/// `Extension<Caller>` and an `Extension<Actor>`; the handler decides what it may do.
pub async fn any_caller(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let caller = identify(&s.keys, &request)?;
    with_actor(&s.keys, caller, request, next).await
}

/// Only the web apps (`APP_TOKEN`).
pub async fn apps_only(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let caller = identify(&s.keys, &request)?;
    caller.require(Caller::App, "use this endpoint")?;
    with_actor(&s.keys, caller, request, next).await
}

/// Only the Settlement app (`SETTLEMENT_TOKEN`).
pub async fn settlement_only(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let caller = identify(&s.keys, &request)?;
    caller.require(Caller::Settlement, "use this endpoint")?;
    with_actor(&s.keys, caller, request, next).await
}

async fn with_actor(
    keys: &Keys,
    caller: Caller,
    mut request: Request,
    next: Next,
) -> Result<Response, AppError> {
    if request.headers().contains_key(OLD_ACTING_USER_HEADER) {
        tracing::warn!(path = %request.uri().path(), "refused: X-Acting-User sent");
        return Err(AppError::BadRequest(format!(
            "X-Acting-User is no longer accepted: send the signed-in person's identity token ({})",
            identity_token::HEADER
        )));
    }
    // Only Identity's word names a person.
    let (user, role) = match request.headers().get(identity_token::HEADER) {
        None => (None, None),
        Some(token) => {
            let who = token
                .to_str()
                .map_err(|_| "not text".to_string())
                .and_then(|t| keys.identity.verify(t))
                .map_err(|e| {
                    tracing::warn!(path = %request.uri().path(), "identity token refused: {e}");
                    AppError::Unauthorized
                })?;
            (Some(Arc::from(who.user.as_str())), Some(who.role))
        }
    };
    let actor = Actor { caller, user, role };
    request.extensions_mut().insert(caller);
    let span = tracing::info_span!("actor", user = actor.user.as_deref().unwrap_or("-"));
    request.extensions_mut().insert(actor);
    use tracing::Instrument;
    Ok(next.run(request).instrument(span).await)
}

fn identify(keys: &Keys, request: &Request) -> Result<Caller, AppError> {
    Caller::from_token(keys, bearer_token(request.headers())).ok_or_else(|| {
        tracing::warn!(path = %request.uri().path(), "request without a valid token");
        AppError::Unauthorized
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::shared_token::SharedToken;

    fn keys() -> Keys {
        let g = sealing::generate_keys();
        Keys {
            sealing: sealing::SealingKey::from_base64(&g.seal_public_key).unwrap(),
            fingerprints: sealing::Fingerprinter::from_base64(&g.fingerprint_key).unwrap(),
            fingerprint_lost: None,
            binder: sealing::Binder::from_base64(&g.binding_key).unwrap(),
            settlement_token: SharedToken::new("SETTLEMENT_TOKEN", &"s".repeat(40), None).unwrap(),
            app_token: SharedToken::new("APP_TOKEN", &"a".repeat(40), Some(&"o".repeat(40)))
                .unwrap(),
            identity: identity_token::Verifier::from_base64(
                &identity_token::generate_keys().unwrap().1,
                identity_token::BROKER,
            )
            .unwrap(),
        }
    }

    #[test]
    fn tokens_identify_callers() {
        let k = keys();
        assert_eq!(Caller::from_token(&k, &"a".repeat(40)), Some(Caller::App));
        assert_eq!(
            Caller::from_token(&k, &"s".repeat(40)),
            Some(Caller::Settlement)
        );
        assert_eq!(
            Caller::from_token(&k, &"o".repeat(40)),
            Some(Caller::App),
            "the token APP_TOKEN replaces, during a change"
        );
        assert_eq!(Caller::from_token(&k, &"u".repeat(40)), None);
        assert_eq!(Caller::from_token(&k, &"a".repeat(39)), None);
        assert_eq!(Caller::from_token(&k, ""), None);
    }

    #[test]
    fn changes_need_a_person() {
        let nobody = Actor {
            caller: Caller::App,
            user: None,
            role: None,
        };
        assert!(matches!(nobody.user(), Err(AppError::BadRequest(_))));
        assert!(matches!(nobody.scope(), Err(AppError::BadRequest(_))));
        let alice = Actor {
            caller: Caller::App,
            user: Some("alice".into()),
            role: Some(Role::User),
        };
        assert!(matches!(alice.user(), Ok("alice")));
    }

    #[test]
    fn scopes() {
        let person = |role| Actor {
            caller: Caller::App,
            user: Some("alice".into()),
            role: Some(role),
        };
        assert!(matches!(person(Role::User).scope(), Ok(Scope::Own(u)) if &*u == "alice"));
        assert!(matches!(person(Role::Admin).scope(), Ok(Scope::All)));
        assert!(person(Role::Admin).require_admin("x").is_ok());
        assert!(matches!(
            person(Role::User).require_admin("x"),
            Err(AppError::Forbidden(_))
        ));
        let settlement = Actor {
            caller: Caller::Settlement,
            user: None,
            role: None,
        };
        assert!(matches!(settlement.scope(), Ok(Scope::All)));
    }

    #[test]
    fn require() {
        assert!(Caller::App.require(Caller::App, "x").is_ok());
        assert!(matches!(
            Caller::App.require(Caller::Settlement, "x"),
            Err(AppError::Forbidden(_))
        ));
    }
}
