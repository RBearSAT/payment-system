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
//! A change also needs `X-Acting-User`: the person signed in to the web app that sent
//! it, which goes into the audit log (see `audit.rs`). The Broker trusts that name only
//! because the request also carries a caller's token, and checks the person is an active
//! user (and, for `/users`, an admin) as part of the change.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use common::{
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
}

impl Actor {
    /// `broker add-admin` creating `name`.
    pub fn setup(name: &str) -> Self {
        Self {
            caller: Caller::Setup,
            user: Some(name.into()),
        }
    }

    /// The person, which every change needs (400 without one).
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
    with_actor(caller, request, next).await
}

/// Only the web apps (`APP_TOKEN`).
pub async fn apps_only(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let caller = identify(&s.keys, &request)?;
    caller.require(Caller::App, "use this endpoint")?;
    with_actor(caller, request, next).await
}

/// Only the Users app (`ADMIN_TOKEN`).
pub async fn admin_only(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let caller = identify(&s.keys, &request)?;
    caller.require(Caller::Admin, "manage users")?;
    with_actor(caller, request, next).await
}

/// Only the Settlement app (`SETTLEMENT_TOKEN`).
pub async fn settlement_only(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let caller = identify(&s.keys, &request)?;
    caller.require(Caller::Settlement, "use this endpoint")?;
    with_actor(caller, request, next).await
}

async fn with_actor(
    caller: Caller,
    mut request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let user = match request.headers().get(ACTING_USER_HEADER) {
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
    let actor = Actor { caller, user };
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
        };
        assert!(matches!(nobody.user(), Err(AppError::BadRequest(_))));
        let alice = Actor {
            caller: Caller::App,
            user: Some("alice".into()),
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
