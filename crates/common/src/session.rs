//! Checking a browser's session with Identity: what every component does on every
//! request (see `webapp.rs` for the middleware, and the Bank's own pages).
//!
//! 1. Read the `__Host-session` cookie. No cookie: not signed in.
//! 2. Ask Identity (`POST {IDENTITY_URL}/internal/sessions/validate`, with
//!    `SESSION_CHECK_TOKEN`) on every request, including a page. A good session comes
//!    back as who it is, their role, when it ends, and an identity token for the Broker;
//!    anything else (401) means sign in. Nothing is remembered, so a sign-out, disable,
//!    demotion, or password change is seen on the next request.
//!
//! Identity unreachable is not a session: the component shows an error page and doesn't
//! send the browser to sign in (fail closed, without a redirect loop). Checking counts
//! as activity. Identity records that at most once a minute, so a session still ends 20
//! minutes after it was last used. A token already issued stays usable at the Broker
//! until that token expires (60 seconds).

use std::time::Duration;

use axum::{
    http::{HeaderMap, Method, StatusCode, header::COOKIE},
    response::{IntoResponse, Redirect, Response},
};
use zeroize::Zeroizing;

use crate::{
    broker::internal_http_client,
    identity_token::{CheckedSession, SessionCheck},
};

/// The session cookie's name (set only by Identity).
pub const COOKIE_NAME: &str = "__Host-session";
/// Where to sign in.
pub const SIGN_IN: &str = "/identity/sign-in";

/// Whether this request can change stored state. Session checks do not use it: every
/// request asks Identity. The cross-origin and content-type checks do.
pub fn is_write(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// The session token in a request's cookies, if any.
pub fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE_NAME)
        .map(|(_, value)| value.to_string())
}

/// Percent-encode a path for a query string (everything but unreserved characters and /).
pub fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Send the browser to sign in, and back to `back_to` afterwards. `expired`: a form was
/// sent without a session, so it wasn't carried out; sign-in says so.
pub fn sign_in_redirect(back_to: &str, expired: bool) -> Response {
    let mut url = format!("{SIGN_IN}?return={}", encode(back_to));
    if expired {
        url.push_str("&expired=1");
    }
    Redirect::to(&url).into_response()
}

/// The answer to "is this browser signed in?".
#[derive(Debug, Clone)]
pub enum Checked {
    /// A good session: who, their role, and an identity token for the Broker.
    Valid(CheckedSession),
    /// No session, or one that's over: sign in.
    SignIn,
    /// Identity couldn't be asked; the details are for the log.
    Unavailable(String),
}

/// Checks sessions with Identity. Every call asks again; a good answer is not remembered.
pub struct SessionChecker {
    http: reqwest::Client,
    url: String,
    check_token: Zeroizing<String>,
}

impl SessionChecker {
    /// From `IDENTITY_URL` (Identity's internal address, e.g. https://identity:3000; for
    /// https it trusts only the CA in `BROKER_CA`) and `SESSION_CHECK_TOKEN`.
    pub fn from_env() -> anyhow::Result<Self> {
        let base = std::env::var("IDENTITY_URL").map_err(|_| {
            anyhow::anyhow!("IDENTITY_URL must be set: where to check sessions (Identity)")
        })?;
        let token = std::env::var("SESSION_CHECK_TOKEN").map_err(|_| {
            anyhow::anyhow!("SESSION_CHECK_TOKEN must be set (from `identity keygen`)")
        })?;
        Self::new(&base, token.trim())
    }

    pub fn new(base: &str, check_token: &str) -> anyhow::Result<Self> {
        if check_token.len() < 32 {
            anyhow::bail!("SESSION_CHECK_TOKEN is too short: use the one `identity keygen` made");
        }
        let https = base.starts_with("https://");
        if !https {
            tracing::warn!(
                "IDENTITY_URL {base} is plain HTTP: session tokens cross the network unencrypted"
            );
        }
        Ok(Self {
            http: internal_http_client("IDENTITY_URL", https, Duration::from_secs(3))?,
            url: format!("{}/internal/sessions/validate", base.trim_end_matches('/')),
            check_token: Zeroizing::new(check_token.to_string()),
        })
    }

    /// Ask Identity whether the session behind `token` is good.
    pub async fn check(&self, token: &str) -> Checked {
        self.ask(token).await
    }

    /// Ask Identity now. The same as [`Self::check`]: a page is not served from memory.
    pub async fn check_fresh(&self, token: &str) -> Checked {
        self.check(token).await
    }

    async fn ask(&self, token: &str) -> Checked {
        let response = crate::request_id::with_request_id(self.http.post(&self.url))
            .bearer_auth(self.check_token.as_str())
            .json(&SessionCheck {
                session: token.to_string(),
            })
            .send()
            .await;
        let response = match response {
            Ok(r) => r,
            Err(e) => {
                return Checked::Unavailable(format!("can't reach Identity at {}: {e}", self.url));
            }
        };
        match response.status() {
            StatusCode::OK => match response.json::<CheckedSession>().await {
                Ok(session) => Checked::Valid(session),
                Err(e) => Checked::Unavailable(format!("Identity's answer didn't make sense: {e}")),
            },
            // No usable session. (A wrong SESSION_CHECK_TOKEN is 401 too: Identity logs
            // that one, as "session check without a valid SESSION_CHECK_TOKEN".)
            StatusCode::UNAUTHORIZED | StatusCode::BAD_REQUEST => Checked::SignIn,
            other => Checked::Unavailable(format!("Identity answered {other}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;
    use chrono::Utc;

    use super::*;

    #[test]
    fn finds_the_cookie() {
        let mut h = HeaderMap::new();
        h.append(COOKIE, HeaderValue::from_static("a=1; __Host-session=abc"));
        assert_eq!(cookie_token(&h).as_deref(), Some("abc"));
        let mut h = HeaderMap::new();
        h.append(COOKIE, HeaderValue::from_static("session=abc"));
        assert_eq!(cookie_token(&h), None);
    }

    #[test]
    fn redirects_to_sign_in() {
        let r = sign_in_redirect("/money/payments?status=pending", false);
        assert_eq!(
            r.headers()["location"],
            "/identity/sign-in?return=/money/payments%3Fstatus%3Dpending"
        );
        let r = sign_in_redirect("/money/payments", true);
        assert_eq!(
            r.headers()["location"],
            "/identity/sign-in?return=/money/payments&expired=1"
        );
    }

    #[test]
    fn needs_a_real_check_token() {
        assert!(SessionChecker::new("http://identity:3000", "short").is_err());
        assert!(SessionChecker::new("http://identity:3000", &"x".repeat(43)).is_ok());
    }

    #[test]
    fn writes_are_not_pages() {
        assert!(!is_write(&Method::GET) && !is_write(&Method::HEAD) && !is_write(&Method::OPTIONS));
        assert!(is_write(&Method::POST) && is_write(&Method::PUT) && is_write(&Method::DELETE));
    }

    /// A stand-in for Identity's validate route. `code` is the HTTP status it answers
    /// with. `admin` chooses the role. `ended` puts `expires_at` in the past.
    #[derive(Clone)]
    struct Fake {
        hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        code: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        admin: std::sync::Arc<std::sync::atomic::AtomicBool>,
        ended: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    async fn fake_identity(fake: Fake) -> String {
        use axum::{Json, extract::State, routing::post};
        use tokio::net::TcpListener;

        async fn validate(
            State(fake): State<Fake>,
            Json(body): Json<SessionCheck>,
        ) -> axum::response::Response {
            use std::sync::atomic::Ordering;

            use crate::users::Role;

            if body.session.is_empty() {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let n = fake.hits.fetch_add(1, Ordering::SeqCst) + 1;
            match fake.code.load(Ordering::SeqCst) {
                200 => {
                    let expires_at = if fake.ended.load(Ordering::SeqCst) {
                        Utc::now() - chrono::Duration::seconds(1)
                    } else {
                        Utc::now() + chrono::Duration::minutes(20)
                    };
                    let role = if fake.admin.load(Ordering::SeqCst) {
                        Role::Admin
                    } else {
                        Role::User
                    };
                    Json(CheckedSession {
                        user: "carol".into(),
                        role,
                        expires_at,
                        // A stand-in, not a signed token. The number shows which answer it was.
                        token: format!("tok-{n}"),
                    })
                    .into_response()
                }
                401 => StatusCode::UNAUTHORIZED.into_response(),
                _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route("/internal/sessions/validate", post(validate))
            .with_state(fake);
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    fn fake() -> Fake {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize};

        Fake {
            hits: Arc::new(AtomicUsize::new(0)),
            code: Arc::new(AtomicUsize::new(200)),
            admin: Arc::new(AtomicBool::new(true)),
            ended: Arc::new(AtomicBool::new(false)),
        }
    }

    fn hits(fake: &Fake) -> usize {
        use std::sync::atomic::Ordering;
        fake.hits.load(Ordering::SeqCst)
    }

    fn valid(checked: &Checked) -> Option<(&str, crate::users::Role, &str)> {
        match checked {
            Checked::Valid(s) => Some((s.user.as_str(), s.role, s.token.as_str())),
            _ => None,
        }
    }

    /// Every request asks Identity. A demotion, Identity being down, and a refusal are
    /// seen on the next request, including a page. Nothing is reused from memory.
    #[tokio::test]
    async fn every_request_asks_identity_again() {
        use std::sync::atomic::Ordering;

        use crate::users::Role;

        let fake = fake();
        let base = fake_identity(fake.clone()).await;
        let checker = SessionChecker::new(&base, &"x".repeat(43)).unwrap();
        let cookie = "browser-session";

        let first = checker.check(cookie).await;
        assert_eq!(
            valid(&first),
            Some(("carol", Role::Admin, "tok-1")),
            "the first page asks Identity"
        );
        let again = checker.check(cookie).await;
        assert_eq!(
            valid(&again),
            Some(("carol", Role::Admin, "tok-2")),
            "the next page asks again and takes a new token"
        );
        assert_eq!(hits(&fake), 2, "a page does not reuse an answer");

        fake.admin.store(false, Ordering::SeqCst);
        let demoted = checker.check(cookie).await;
        assert_eq!(
            valid(&demoted).map(|(_, role, token)| (role, token)),
            Some((Role::User, "tok-3")),
            "a page sees a demotion at once"
        );

        fake.code.store(503, Ordering::SeqCst);
        assert!(
            matches!(checker.check(cookie).await, Checked::Unavailable(_)),
            "a page is refused when Identity can't be asked"
        );
        assert!(
            matches!(checker.check_fresh(cookie).await, Checked::Unavailable(_)),
            "a change is refused when Identity can't be asked"
        );

        fake.code.store(401, Ordering::SeqCst);
        assert!(matches!(checker.check(cookie).await, Checked::SignIn));
        assert!(
            matches!(checker.check_fresh(cookie).await, Checked::SignIn),
            "a page and a change both see that the session is over"
        );
        assert_eq!(hits(&fake), 7, "every one of those asked Identity");
    }
}
