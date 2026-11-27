//! Who's calling. Every endpoint except `/health`, `/health/db` and `/status` needs
//! `Authorization: Bearer <token>`, and the token says who the caller is:
//!
//! | Token              | Caller                                  | May                                     |
//! |--------------------|-----------------------------------------|-----------------------------------------|
//! | `APP_TOKEN`        | the web apps (Payments, Transfers, Accounts, Money) | accounts, instructions, cancel, `/summary` |
//! | `SETTLEMENT_TOKEN` | the Settlement app                      | `/settlement/…`, read instructions, record bank results (completed / failed) |
//!
//! So a bank result can only come from the Settlement app, and nothing else that can
//! reach the Broker can create, cancel or settle anything without a token.

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use common::server::{bearer_token, secrets_match};

use crate::{AppState, Keys, error::AppError};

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
        let app = secrets_match(token.as_bytes(), keys.app_token.as_bytes());
        let settlement = secrets_match(token.as_bytes(), keys.settlement_token.as_bytes());
        match (app, settlement) {
            (true, _) => Some(Self::App),
            (_, true) => Some(Self::Settlement),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::App => "the web apps",
            Self::Settlement => "the Settlement app",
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

/// Identify the caller (401 without a known token) and hand it to the handler as an
/// `Extension<Caller>`; the handler decides what that caller may do.
pub async fn any_caller(
    State(s): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let caller = identify(&s.keys, &request)?;
    request.extensions_mut().insert(caller);
    Ok(next.run(request).await)
}

/// Only the web apps (`APP_TOKEN`).
pub async fn apps_only(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    identify(&s.keys, &request)?.require(Caller::App, "use this endpoint")?;
    Ok(next.run(request).await)
}

/// Only the Settlement app (`SETTLEMENT_TOKEN`).
pub async fn settlement_only(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    identify(&s.keys, &request)?.require(Caller::Settlement, "use this endpoint")?;
    Ok(next.run(request).await)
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
        assert_eq!(Caller::from_token(&k, &"a".repeat(39)), None);
        assert_eq!(Caller::from_token(&k, ""), None);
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
