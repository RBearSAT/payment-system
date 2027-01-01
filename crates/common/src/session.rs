//! Checking a browser's session with Identity: what every component does on every
//! request (see `webapp.rs` for the middleware, and the Bank's own pages).
//!
//! 1. Read the `__Host-session` cookie. No cookie: not signed in.
//! 2. Ask Identity (`POST {IDENTITY_URL}/internal/sessions/validate`, with
//!    `SESSION_CHECK_TOKEN`). A good session comes back as who it is, their role, when it
//!    ends, and an identity token for the Broker; anything else (401) means sign in.
//! 3. Remember a good answer for at most [`CACHE_FOR`] (10 s), and never past the
//!    session's end. A page (GET, HEAD, OPTIONS) may use that answer, so Identity sees
//!    at most one such check per session per component every 10 s. A change asks again
//!    ([`SessionChecker::check_fresh`]): a sign-out, disable, demotion, or password
//!    change is not carried out on a remembered answer, and a refusal forgets it.
//!
//! Identity unreachable is neither: the component shows an error page and doesn't send
//! the browser to sign in (fail closed, without a redirect loop). A change fails the
//! same way and does not fall back to the remembered answer.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    http::{HeaderMap, Method, StatusCode, header::COOKIE},
    response::{IntoResponse, Redirect, Response},
};
use chrono::Utc;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{
    broker::internal_http_client,
    identity_token::{CheckedSession, SessionCheck},
};

/// The session cookie's name (set only by Identity).
pub const COOKIE_NAME: &str = "__Host-session";
/// Where to sign in.
pub const SIGN_IN: &str = "/identity/sign-in";
/// Longest a good answer is remembered for a page. A change does not use it.
pub const CACHE_FOR: Duration = Duration::from_secs(10);

/// Whether this request can change something. Pages (GET, HEAD, OPTIONS) may use a
/// remembered session; anything else asks Identity again.
pub fn is_write(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}
/// Most sessions remembered at once; past that, the expired ones are dropped first.
const CACHE_MAX: usize = 10_000;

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

struct Remembered {
    session: CheckedSession,
    until: Instant,
}

fn cache_key(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// Checks sessions with Identity, remembering good answers briefly.
pub struct SessionChecker {
    http: reqwest::Client,
    url: String,
    check_token: Zeroizing<String>,
    cache: Mutex<HashMap<[u8; 32], Remembered>>,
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
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// Is the session behind `token` good? A page may use a good answer remembered for
    /// up to [`CACHE_FOR`]. A change must call [`Self::check_fresh`] instead.
    pub async fn check(&self, token: &str) -> Checked {
        let key = cache_key(token);
        if let Some(session) = self.remembered(&key) {
            return Checked::Valid(session);
        }
        self.refresh(token, key).await
    }

    /// Ask Identity now, even when a good answer is remembered.
    ///
    /// A write uses this so a sign-out, disable, demotion, or password change is not
    /// carried out on a remembered answer. The new answer replaces what was remembered:
    /// a refusal forgets it, and a new role or identity token replaces the old one.
    /// Identity unreachable is [`Checked::Unavailable`] and is not replaced by the
    /// remembered answer. A page may still use that remembered answer until it expires.
    pub async fn check_fresh(&self, token: &str) -> Checked {
        self.refresh(token, cache_key(token)).await
    }

    /// A remembered answer that is still inside its time, if any.
    fn remembered(&self, key: &[u8; 32]) -> Option<CheckedSession> {
        let now = Instant::now();
        self.cache
            .lock()
            .unwrap()
            .get(key)
            .filter(|r| r.until > now)
            .map(|r| r.session.clone())
    }

    /// Ask Identity and store the answer. A [`Checked::Valid`] is kept for at most
    /// [`CACHE_FOR`] and never past the session's own end. [`Checked::SignIn`] forgets
    /// it. [`Checked::Unavailable`] leaves whatever was already remembered.
    async fn refresh(&self, token: &str, key: [u8; 32]) -> Checked {
        let checked = self.ask(token).await;
        let now = Instant::now();
        let mut cache = self.cache.lock().unwrap();
        match &checked {
            Checked::Valid(session) => {
                // Never past the session's own end.
                let left = (session.expires_at - Utc::now())
                    .to_std()
                    .unwrap_or_default();
                if cache.len() >= CACHE_MAX {
                    cache.retain(|_, r| r.until > now);
                    if cache.len() >= CACHE_MAX {
                        cache.clear();
                    }
                }
                cache.insert(
                    key,
                    Remembered {
                        session: session.clone(),
                        until: now + CACHE_FOR.min(left),
                    },
                );
            }
            Checked::SignIn => {
                cache.remove(&key);
            }
            Checked::Unavailable(_) => {}
        }
        checked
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

    /// Forget every remembered answer (for tests).
    pub fn forget_all(&self) {
        self.cache.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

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

    /// A page may reuse a good answer. A change asks again, and a refusal or a new
    /// role replaces what the next page sees. An ended session is not remembered.
    /// Identity being down fails the change and leaves the page's answer in place.
    #[tokio::test]
    async fn a_change_rechecks_and_a_refusal_forgets_the_session() {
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
        assert_eq!(valid(&again), Some(("carol", Role::Admin, "tok-1")));
        assert_eq!(hits(&fake), 1, "a page reuses the remembered answer");

        fake.admin.store(false, Ordering::SeqCst);
        let still = checker.check(cookie).await;
        assert_eq!(
            valid(&still).map(|(_, role, _)| role),
            Some(Role::Admin),
            "a page still has the remembered role"
        );
        let fresh = checker.check_fresh(cookie).await;
        assert_eq!(
            valid(&fresh),
            Some(("carol", Role::User, "tok-2")),
            "a change asks again and takes the new role and token"
        );
        let page = checker.check(cookie).await;
        assert_eq!(
            valid(&page).map(|(_, role, token)| (role, token)),
            Some((Role::User, "tok-2")),
            "the next page sees the answer the change just stored"
        );

        fake.code.store(503, Ordering::SeqCst);
        assert!(
            matches!(checker.check_fresh(cookie).await, Checked::Unavailable(_)),
            "a change does not fall back to the remembered answer"
        );
        assert_eq!(
            valid(&checker.check(cookie).await).map(|(_, role, _)| role),
            Some(Role::User),
            "a page may still use the answer from before Identity was down"
        );

        fake.code.store(401, Ordering::SeqCst);
        assert!(matches!(checker.check_fresh(cookie).await, Checked::SignIn));
        assert!(
            matches!(checker.check(cookie).await, Checked::SignIn),
            "a refusal forgets the remembered answer"
        );
        // The page's check above asked too, because the refusal had forgotten it.
        let after_refusal = hits(&fake);

        fake.code.store(200, Ordering::SeqCst);
        fake.ended.store(true, Ordering::SeqCst);
        assert!(matches!(checker.check(cookie).await, Checked::Valid(_)));
        assert!(
            matches!(checker.check(cookie).await, Checked::Valid(_)),
            "an answer is not remembered past the session's own end"
        );
        assert_eq!(hits(&fake), after_refusal + 2);
    }
}
