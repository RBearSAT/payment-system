//! The shell every web app (Payments, Transfers, Accounts, Settlement, Money) runs on.
//!
//! Every app gets, for free: the shared layout (`templates/base.html`) with a header
//! and nav, the connectivity page at `/connectivity` (app → Broker → database), the
//! stylesheet, `/health`, error pages and security headers. Each app passes in its own
//! pages as a [`Router<AppContext>`] when it calls [`run`].
//!
//! Every page needs a sign-in (HTTP Basic: `WEB_USERNAME`, default `admin`, and
//! `WEB_PASSWORD`); only `/health` (for probes and the Money hub) and the stylesheet are
//! open. Forms only work when sent from the app's own pages: a `POST` from another site
//! is refused (see [`is_cross_origin`]), so a page elsewhere can't use a signed-in
//! browser to create payments or write files.
//!
//! For a list of one instruction kind, use [`crate::instruction_pages`] (as the Payments
//! and Transfers apps do). For pages of its own, an app's templates can extend the shared
//! layout with `{% extends "base.html" %}` once the app has an `askama.toml` containing
//! `[general] dirs = ["templates", "../../crates/common/templates"]`. The page struct
//! then needs an `app: &'static AppInfo` field for the header.

use std::{
    env,
    sync::{Arc, OnceLock},
    time::Instant,
};

use askama::Template;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{
        HeaderMap, Method, StatusCode,
        header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HOST, ORIGIN, WWW_AUTHENTICATE},
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::{
    broker::{BrokerClient, BrokerError, BrokerStatus},
    server::{self, VERSION, secrets_match},
};

/// What makes each web app different.
pub struct AppInfo {
    /// Display name, e.g. "Payments".
    pub name: &'static str,
    /// Used for the CSS theme class, e.g. "payments".
    pub slug: &'static str,
    pub description: &'static str,
    /// The app's own header links ("Connectivity" is always added after them).
    pub nav: &'static [NavLink],
    /// The setting holding this app's Broker token, sent on every call (including the
    /// connectivity check): `APP_TOKEN` for most apps, `SETTLEMENT_TOKEN` for Settlement.
    pub broker_token: &'static str,
}

pub struct NavLink {
    pub label: &'static str,
    pub href: &'static str,
}

/// Handed to every page handler: which app this is, and the Broker client.
#[derive(Clone)]
pub struct AppContext {
    pub app: &'static AppInfo,
    pub broker: BrokerClient,
    hostname: Arc<str>,
}

/// Set once in `run`, so error pages (which have no request state) can show the header.
static CURRENT_APP: OnceLock<&'static AppInfo> = OnceLock::new();

/// Where the header's "Payment System" link goes: the Money hub. From HUB_URL; when it's
/// unset (as in the hub itself) the link goes to this app's own home page.
static HUB_URL: OnceLock<String> = OnceLock::new();

/// The Money hub's address, for the shared header.
pub fn hub_url() -> &'static str {
    HUB_URL.get().map(String::as_str).unwrap_or("/")
}

/// Start a web app with its own `pages` merged in. Reads BROKER_URL (default
/// http://localhost:8080), PORT (default 3000), WEB_USERNAME / WEB_PASSWORD (the
/// sign-in) and, if the app uses it, APP_TOKEN (for the Broker).
pub async fn run(app: &'static AppInfo, pages: Router<AppContext>) -> anyhow::Result<()> {
    server::init_tracing();
    CURRENT_APP.set(app).ok();
    if let Ok(url) = env::var("HUB_URL") {
        HUB_URL.set(url).ok();
    }
    let login = Arc::new(Login::from_env()?);
    let token = env::var(app.broker_token).map_err(|_| {
        anyhow::anyhow!(
            "{} must be set (generate keys with `settlement-app keygen`)",
            app.broker_token
        )
    })?;
    let token = Some(Zeroizing::new(token.trim().to_string()));

    // In Kubernetes and Compose this is http://broker:8080 (the service name).
    let broker_url = env::var("BROKER_URL").unwrap_or_else(|_| "http://localhost:8080".into());
    let ctx = AppContext {
        app,
        broker: BrokerClient::new(&broker_url, token)?,
        hostname: server::hostname().into(),
    };
    tracing::info!(
        "{} app starting, using the Broker at {broker_url}",
        app.name
    );

    // Everything here needs a sign-in, unknown paths included (the fallback), so a 404
    // doesn't tell anyone which pages exist.
    let signed_in = pages
        .route("/connectivity", get(connectivity))
        .route("/status", get(status_json))
        .fallback(|| async { PageError::NotFound })
        .layer(middleware::from_fn(same_origin_forms))
        .layer(middleware::from_fn_with_state(login, require_login));
    let open = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/static/style.css", get(stylesheet));
    let router = signed_in.merge(open).with_state(ctx);

    server::serve(
        server::security_headers(router),
        server::port_from_env(3000),
    )
    .await
}

/// For apps with no pages of their own yet: send `/` to the connectivity page.
pub fn connectivity_home() -> Router<AppContext> {
    Router::new().route("/", get(|| async { Redirect::to("/connectivity") }))
}

/// Render a template, turning a template failure into an error page.
pub fn render(page: impl Template) -> Result<Html<String>, PageError> {
    page.render().map(Html).map_err(|e| {
        tracing::error!("template error: {e}");
        PageError::Internal
    })
}

/// One link in a row of filter tabs ("All", "Pending", …).
pub struct Tab {
    pub label: &'static str,
    pub href: String,
    pub active: bool,
}

/// The Broker's messages are lowercase ("amount must be…"); start sentences with a capital.
pub fn capitalize(msg: &str) -> String {
    let mut chars = msg.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A one-line message shown at the top of a page ("Payment #12 created.").
pub struct Notice {
    pub text: String,
    pub is_error: bool,
}

impl Notice {
    pub fn info(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }
}

// ---- Sign-in ----

/// The one web sign-in, shared by every app.
struct Login {
    username: String,
    password: Zeroizing<String>,
}

/// Shortest `WEB_PASSWORD` accepted (`settlement-app keygen` makes 24 characters).
const MIN_PASSWORD_LEN: usize = 16;

impl Login {
    fn from_env() -> anyhow::Result<Self> {
        let username = env::var("WEB_USERNAME").unwrap_or_else(|_| "admin".into());
        let password = Zeroizing::new(env::var("WEB_PASSWORD").map_err(|_| {
            anyhow::anyhow!("WEB_PASSWORD must be set (generate one with `settlement-app keygen`)")
        })?);
        Self::new(username.trim(), password.trim())
    }

    fn new(username: &str, password: &str) -> anyhow::Result<Self> {
        if username.is_empty() || username.contains(':') {
            anyhow::bail!("WEB_USERNAME must not be empty or contain ':'");
        }
        if password.chars().count() < MIN_PASSWORD_LEN {
            anyhow::bail!("WEB_PASSWORD must be at least {MIN_PASSWORD_LEN} characters");
        }
        Ok(Self {
            username: username.into(),
            password: Zeroizing::new(password.into()),
        })
    }

    /// Whether `Authorization: Basic …` holds the right name and password. `None` when
    /// there's no such header (a browser's first request, before it asks the user).
    fn check(&self, headers: &HeaderMap) -> Option<bool> {
        let encoded = headers
            .get(AUTHORIZATION)?
            .to_str()
            .ok()?
            .strip_prefix("Basic ")?;
        let Ok(decoded) = BASE64.decode(encoded.trim()).map(Zeroizing::new) else {
            return Some(false);
        };
        let Some(colon) = decoded.iter().position(|&b| b == b':') else {
            return Some(false);
        };
        let (user, pass) = (&decoded[..colon], &decoded[colon + 1..]);
        // Check both, always, so the time taken doesn't say which one was wrong.
        let user_ok = secrets_match(user, self.username.as_bytes());
        let pass_ok = secrets_match(pass, self.password.as_bytes());
        Some(user_ok & pass_ok)
    }
}

async fn require_login(State(login): State<Arc<Login>>, request: Request, next: Next) -> Response {
    let given = login.check(request.headers());
    if given == Some(true) {
        return next.run(request).await;
    }
    if given == Some(false) {
        tracing::warn!(path = %request.uri().path(), "sign-in refused: wrong name or password");
    }
    (
        StatusCode::UNAUTHORIZED,
        [(
            WWW_AUTHENTICATE,
            r#"Basic realm="Payment System", charset="UTF-8""#,
        )],
        "Sign in to use the Payment System.",
    )
        .into_response()
}

// ---- Cross-site forms ----

/// Refuse any request that changes something (anything but GET, HEAD, OPTIONS) when a
/// browser says it came from another site.
async fn same_origin_forms(request: Request, next: Next) -> Response {
    let safe = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    if !safe && is_cross_origin(request.headers()) {
        tracing::warn!(path = %request.uri().path(), "cross-site request refused");
        return PageError::Forbidden.into_response();
    }
    next.run(request).await
}

/// Whether a browser sent this request from a page on another origin.
///
/// Browsers add `Sec-Fetch-Site` to every request; only `same-origin` (our own page)
/// and `none` (typed in, or a bookmark) are ours. `same-site` is refused too: on
/// `*.localhost` every app is the same site as the others. Older browsers send only
/// `Origin`, which must then be this host. A request with neither isn't from a browser
/// (curl, a script), and a cross-site attack needs a browser, so it's let through: the
/// sign-in still applies.
fn is_cross_origin(headers: &HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return !matches!(site.as_bytes(), b"same-origin" | b"none");
    }
    let Some(origin) = headers.get(ORIGIN) else {
        return false;
    };
    // "http://payments.localhost" → "payments.localhost". "null" (sandboxed or
    // privacy-sensitive pages) has no host, so it never matches.
    let origin_host = origin
        .to_str()
        .ok()
        .and_then(|o| o.split_once("://"))
        .map(|(_, host)| host);
    let host = headers.get(HOST).and_then(|h| h.to_str().ok());
    match (origin_host, host) {
        (Some(o), Some(h)) => !o.eq_ignore_ascii_case(h),
        _ => true,
    }
}

// ---- Error pages ----

/// Returned by page handlers; becomes an HTML error page in the shared layout.
#[derive(Debug)]
pub enum PageError {
    NotFound,
    /// Bad input; the message is shown to the user.
    BadRequest(String),
    /// A form sent from another site.
    Forbidden,
    /// The Broker couldn't be reached or failed.
    Unavailable(String),
    Internal,
}

impl From<BrokerError> for PageError {
    fn from(e: BrokerError) -> Self {
        match e {
            BrokerError::NotFound => PageError::NotFound,
            BrokerError::Rejected(msg) => PageError::BadRequest(msg),
            BrokerError::Unavailable(msg) => PageError::Unavailable(msg),
        }
    }
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage {
    app: &'static AppInfo,
    status: u16,
    title: &'static str,
    message: String,
}

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        let (status, title, message) = match self {
            PageError::NotFound => (
                StatusCode::NOT_FOUND,
                "Not found",
                "That page or record doesn't exist.".to_string(),
            ),
            PageError::BadRequest(msg) => (StatusCode::BAD_REQUEST, "Can't do that", msg),
            PageError::Forbidden => (
                StatusCode::FORBIDDEN,
                "Not allowed",
                "That form was sent from another site, so it was refused. Open this app's own \
                 page and try again."
                    .to_string(),
            ),
            PageError::Unavailable(detail) => {
                // Log the details; show the user something they can act on.
                tracing::error!("{detail}");
                (
                    StatusCode::BAD_GATEWAY,
                    "Service unavailable",
                    "The Payment Broker isn't responding. Try again shortly, or check the \
                     Connectivity page."
                        .to_string(),
                )
            }
            PageError::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                "An unexpected error occurred. It has been logged.".to_string(),
            ),
        };
        let Some(app) = CURRENT_APP.get().copied() else {
            return (status, message).into_response();
        };
        let page = ErrorPage {
            app,
            status: status.as_u16(),
            title,
            message,
        };
        match page.render() {
            Ok(html) => (status, Html(html)).into_response(),
            Err(_) => (status, "error").into_response(),
        }
    }
}

// ---- Connectivity check ----

/// One end-to-end connectivity check, as seen from this app.
#[derive(Serialize)]
struct SystemStatus {
    app: &'static str,
    version: &'static str,
    hostname: String,
    checked_at: String,
    broker: BrokerLink,
}

#[derive(Serialize)]
struct BrokerLink {
    url: String,
    reachable: bool,
    /// Round trip app → Broker → database → back, in milliseconds.
    latency_ms: Option<f64>,
    error: Option<String>,
    status: Option<BrokerStatus>,
}

impl SystemStatus {
    /// "ok", "down", or "unknown" (the Broker couldn't be asked).
    fn database_state(&self) -> &'static str {
        match &self.broker.status {
            Some(s) if s.database.connected => "ok",
            Some(_) => "down",
            None => "unknown",
        }
    }
}

async fn check(ctx: &AppContext) -> SystemStatus {
    let started = Instant::now();
    let result = ctx.broker.status().await;
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    let url = ctx.broker.base_url().to_string();
    let broker = match result {
        Ok(status) => BrokerLink {
            url,
            reachable: true,
            latency_ms: Some(elapsed_ms),
            error: None,
            status: Some(status),
        },
        Err(e) => {
            tracing::warn!("broker check failed: {e}");
            BrokerLink {
                url,
                reachable: false,
                latency_ms: None,
                error: Some(e.to_string()),
                status: None,
            }
        }
    };

    SystemStatus {
        app: ctx.app.name,
        version: VERSION,
        hostname: ctx.hostname.to_string(),
        checked_at: chrono::Utc::now()
            .format("%Y-%m-%d %H:%M:%S UTC")
            .to_string(),
        broker,
    }
}

#[derive(Template)]
#[template(path = "connectivity.html")]
struct ConnectivityPage {
    app: &'static AppInfo,
    status: SystemStatus,
}

async fn connectivity(State(ctx): State<AppContext>) -> Result<Html<String>, PageError> {
    render(ConnectivityPage {
        app: ctx.app,
        status: check(&ctx).await,
    })
}

/// The same check as JSON, for curl and scripts.
async fn status_json(State(ctx): State<AppContext>) -> Json<SystemStatus> {
    Json(check(&ctx).await)
}

/// The stylesheet is compiled into the binary, so there's no static folder to deploy.
async fn stylesheet() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "text/css; charset=utf-8"),
            // Re-check on every load, so CSS changes show up right away.
            (CACHE_CONTROL, "no-cache"),
        ],
        include_str!("../static/style.css"),
    )
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_static(v));
        }
        h
    }

    fn basic(user_pass: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        let value = format!("Basic {}", BASE64.encode(user_pass));
        h.insert(AUTHORIZATION, HeaderValue::from_str(&value).unwrap());
        h
    }

    #[test]
    fn sign_in() {
        let login = Login::new("admin", "correct horse battery").unwrap();
        assert_eq!(
            login.check(&basic("admin:correct horse battery")),
            Some(true)
        );
        assert_eq!(login.check(&basic("admin:wrong password!!")), Some(false));
        assert_eq!(
            login.check(&basic("root:correct horse battery")),
            Some(false)
        );
        assert_eq!(login.check(&basic("no colon")), Some(false));
        assert_eq!(
            login.check(&headers(&[("authorization", "Basic !!!")])),
            Some(false)
        );
        assert_eq!(
            login.check(&headers(&[("authorization", "Bearer x")])),
            None
        );
        assert_eq!(login.check(&HeaderMap::new()), None);
        // Only the first colon separates: the password may contain more.
        let colons = Login::new("admin", "pass:word:with:colons").unwrap();
        assert_eq!(
            colons.check(&basic("admin:pass:word:with:colons")),
            Some(true)
        );
    }

    #[test]
    fn sign_in_settings_are_checked() {
        assert!(Login::new("admin", "short").is_err());
        assert!(Login::new("", "long enough password").is_err());
        assert!(Login::new("a:b", "long enough password").is_err());
    }

    #[test]
    fn cross_origin() {
        // Browsers that send Sec-Fetch-Site.
        assert!(!is_cross_origin(&headers(&[(
            "sec-fetch-site",
            "same-origin"
        )])));
        assert!(!is_cross_origin(&headers(&[("sec-fetch-site", "none")])));
        assert!(is_cross_origin(&headers(&[(
            "sec-fetch-site",
            "cross-site"
        )])));
        assert!(is_cross_origin(&headers(&[(
            "sec-fetch-site",
            "same-site"
        )])));
        // Origin only: it must be this host.
        let same = headers(&[
            ("origin", "http://Payments.localhost"),
            ("host", "payments.localhost"),
        ]);
        assert!(!is_cross_origin(&same));
        let other = headers(&[
            ("origin", "http://evil.example"),
            ("host", "payments.localhost"),
        ]);
        assert!(is_cross_origin(&other));
        let port = headers(&[
            ("origin", "http://localhost:8002"),
            ("host", "localhost:8001"),
        ]);
        assert!(is_cross_origin(&port));
        assert!(is_cross_origin(&headers(&[
            ("origin", "null"),
            ("host", "localhost")
        ])));
        // Neither header: not a browser.
        assert!(!is_cross_origin(&headers(&[("host", "localhost")])));
    }
}
