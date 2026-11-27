//! Who's calling. Every endpoint except `/health`, `/health/db` and `/status` needs
//! `Authorization: Bearer <token>`, and the token says who the caller is:
//!
//! | Token              | Caller                                  | May                                     |
//! |--------------------|-----------------------------------------|-----------------------------------------|
//! | `APP_TOKEN`        | the web apps (Payments, Transfers, Accounts, Money) | accounts, instructions, cancel, `/summary` |
//! | `SETTLEMENT_TOKEN` | the Settlement app                      | `/settlement/…`, read instructions, record bank results (completed / failed) |
//! | `ADMIN_TOKEN`      | the Users app                           | `/users/…` (and only for a signed-in admin) |
//!
//! Every caller may check a sign-in (`/auth/sign-in`) and change the signed-in person's
//! own password (`/auth/password`).
//!
//! So a bank result can only come from the Settlement app, and nothing else that can
//! reach the Broker can create, cancel or settle anything without a token.
//!
//! A change also needs the person signed in to the component that sent it, for the audit
//! log (see `audit.rs`). The components send Identity's token for them
//! (`X-Identity-Token`, checked with `IDENTITY_PUBLIC_KEY`): the name comes from the
//! token, so a component can't act for anyone but who is signed in to it, and Identity has
//! already checked they're active. `X-Acting-User` on its own (the old way, until the
//! Broker's own users go) is trusted only with a caller's token, and the person must be an
//! active user in the Broker's `users` table (and, for `/users`, an admin).

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use common::{
    identity_token,
    server::{bearer_token, secrets_match},
    users::{ACTING_USER_HEADER, valid_name},
};

use crate::{AppState, Keys, error::AppError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// A web app, with `APP_TOKEN`.
    App,
    /// The Settlement app, with `SETTLEMENT_TOKEN`.
    Settlement,
    /// The Users app, with `ADMIN_TOKEN`.
    Admin,
    /// `broker add-admin`, run by whoever operates the Broker (no token).
    Setup,
}

impl Caller {
    /// Who holds `token`, if anyone.
    fn from_token(keys: &Keys, token: &str) -> Option<Self> {
        // Check them all, always, so the time taken doesn't say which one it nearly was.
        let app = secrets_match(token.as_bytes(), keys.app_token.as_bytes());
        let settlement = secrets_match(token.as_bytes(), keys.settlement_token.as_bytes());
        let admin = secrets_match(token.as_bytes(), keys.admin_token.as_bytes());
        match (app, settlement, admin) {
            (true, _, _) => Some(Self::App),
            (_, true, _) => Some(Self::Settlement),
            (_, _, true) => Some(Self::Admin),
            _ => None,
        }
    }

    /// How the audit log names this caller.
    pub fn via(self) -> &'static str {
        match self {
            Self::App => "web apps",
            Self::Settlement => "settlement",
            Self::Admin => "users app",
            Self::Setup => "setup",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::App => "the web apps",
            Self::Settlement => "the Settlement app",
            Self::Admin => "the Users app",
            Self::Setup => "broker add-admin",
        }
    }

    /// 403 unless the caller is `wanted`; `what` finishes "only … may …".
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

/// Who is behind a request: the caller (from its token) and the person signed in to it.
#[derive(Debug, Clone)]
pub struct Actor {
    pub caller: Caller,
    user: Option<Arc<str>>,
    /// The name came from an identity token Identity signed (so Identity checked they're
    /// an active user moments ago), not just from `X-Acting-User`.
    pub verified: bool,
}

impl Actor {
    /// `broker add-admin` creating `name`.
    pub fn setup(name: &str) -> Self {
        Self {
            caller: Caller::Setup,
            user: Some(name.into()),
            verified: false,
        }
    }

    /// The person, which every change needs (400 without one).
    /// A service acting on its own, for no one in particular (the Settlement app
    /// re-sealing account numbers when it starts). Logged under `name`, with no check
    /// against the users table.
    pub fn service(caller: Caller, name: &str) -> Self {
        Self {
            caller,
            user: Some(name.into()),
            verified: true,
        }
    }

    /// Whether the call named a person.
    pub fn is_named(&self) -> bool {
        self.user.is_some()
    }

    pub fn user(&self) -> Result<&str, AppError> {
        self.user.as_deref().ok_or_else(|| {
            AppError::BadRequest(format!(
                "a change needs the signed-in person's name ({ACTING_USER_HEADER})"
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

/// Only the Users app (`ADMIN_TOKEN`).
pub async fn admin_only(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let caller = identify(&s.keys, &request)?;
    caller.require(Caller::Admin, "manage users")?;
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
    let named = match request.headers().get(ACTING_USER_HEADER) {
        None => None,
        Some(v) => match v.to_str() {
            Ok(name) if valid_name(name) => Some(Arc::from(name)),
            _ => {
                return Err(AppError::BadRequest(format!(
                    "{ACTING_USER_HEADER} must be 1-64 letters, digits, '.', '_', '-' or '@'"
                )));
            }
        },
    };
    // Identity's word, when there is one, settles who it is.
    let (user, verified) = match request.headers().get(identity_token::HEADER) {
        None => (named, false),
        Some(token) => {
            let who = token
                .to_str()
                .map_err(|_| "not text".to_string())
                .and_then(|t| keys.identity.verify(t))
                .map_err(|e| {
                    tracing::warn!(path = %request.uri().path(), "identity token refused: {e}");
                    AppError::Unauthorized
                })?;
            if named.as_deref().is_some_and(|n| n != who.user) {
                tracing::warn!(user = %who.user, "refused: X-Acting-User names someone else");
                return Err(AppError::BadRequest(format!(
                    "{ACTING_USER_HEADER} doesn't match the identity token"
                )));
            }
            (Some(Arc::from(who.user.as_str())), true)
        }
    };
    let actor = Actor {
        caller,
        user,
        verified,
    };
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

    fn keys() -> Keys {
        let g = sealing::generate_keys();
        Keys {
            sealing: sealing::SealingKey::from_base64(&g.seal_public_key).unwrap(),
            fingerprints: sealing::Fingerprinter::from_base64(&g.fingerprint_key).unwrap(),
            settlement_token: zeroize::Zeroizing::new("s".repeat(40)),
            app_token: zeroize::Zeroizing::new("a".repeat(40)),
            admin_token: zeroize::Zeroizing::new("u".repeat(40)),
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
        assert_eq!(Caller::from_token(&k, &"u".repeat(40)), Some(Caller::Admin));
        assert_eq!(Caller::from_token(&k, &"a".repeat(39)), None);
        assert_eq!(Caller::from_token(&k, ""), None);
    }

    #[test]
    fn changes_need_a_person() {
        let nobody = Actor {
            caller: Caller::App,
            user: None,
            verified: false,
        };
        assert!(matches!(nobody.user(), Err(AppError::BadRequest(_))));
        let alice = Actor {
            caller: Caller::App,
            user: Some("alice".into()),
            verified: true,
        };
        assert!(matches!(alice.user(), Ok("alice")));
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
