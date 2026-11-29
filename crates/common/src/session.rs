//! Checking a browser's session with Identity: what every component does on every
//! request (see `webapp.rs` for the middleware, and the Bank's own pages).
//!
//! 1. Read the `__Host-session` cookie. No cookie: not signed in.
//! 2. Ask Identity (`POST {IDENTITY_URL}/internal/sessions/validate`, with
//!    `SESSION_CHECK_TOKEN`). A good session comes back as who it is, their role, when it
//!    ends, and an identity token for the Broker; anything else (401) means sign in.
//! 3. Remember a good answer for at most [`CACHE_FOR`] (10 s), and never past the
//!    session's end. So a sign-out or a disabled user reaches every component within
//!    10 s, and Identity sees at most one check per session per component every 10 s.
//!
//! Identity unreachable is neither: the component shows an error page and doesn't send
//! the browser to sign in (fail closed, without a redirect loop).

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    http::{HeaderMap, StatusCode, header::COOKIE},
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
/// Longest a good answer is remembered.
pub const CACHE_FOR: Duration = Duration::from_secs(10);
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

    /// Is the session behind `token` good? Remembered for up to [`CACHE_FOR`].
    pub async fn check(&self, token: &str) -> Checked {
        let key: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let now = Instant::now();
        if let Some(r) = self.cache.lock().unwrap().get(&key)
            && r.until > now
        {
            return Checked::Valid(r.session.clone());
        }
        let checked = self.ask(token).await;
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
}
