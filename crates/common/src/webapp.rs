//! The shell every web app (Payments, Transfers, Accounts, Settlement, Money) runs on.
//!
//! Every app gets, for free: the shared layout (`templates/base.html`) with a header
//! and nav, the connectivity page at `/connectivity` (app → Broker → database), the
//! stylesheet, `/health`, error pages and security headers. Each app passes in its own
//! pages as a [`Router<AppContext>`] when it calls [`run`].
//!
//! Every page needs a personal sign-in (HTTP Basic, checked by the Broker against its
//! `users` table, see [`crate::users`]); only `/health` (for probes and the Money hub) and
//! the stylesheet are open. Who signed in goes to the Broker with each call, for its audit
//! log, and everyone can change their own password at `/password`. Forms only work when sent from the app's own pages: a `POST` from another site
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
    net::{IpAddr, SocketAddr},
    sync::{Arc, OnceLock},
    time::Instant,
};

use askama::Template;
use axum::{
    Json, Router,
    extract::{ConnectInfo, Form, Request, State},
    http::{
        HeaderMap, HeaderValue, Method, StatusCode,
        header::{
            AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HOST, ORIGIN, RETRY_AFTER, WWW_AUTHENTICATE,
        },
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use serde::Serialize;
use tracing::Instrument;
use zeroize::Zeroizing;

use crate::{
    broker::{BrokerClient, BrokerError, BrokerStatus},
    server::{self, VERSION},
    users::{self, PasswordChange, Role, SignIns},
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
    /// connectivity check): `APP_TOKEN` for most apps, `SETTLEMENT_TOKEN` for Settlement,
    /// `ADMIN_TOKEN` for Users.
    pub broker_token: &'static str,
    /// Only admins may sign in (the Users app).
    pub admins_only: bool,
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
    sign_ins: Arc<SignIns>,
    /// `BEHIND_PROXY=true`: only a proxy (Traefik) can reach this app, so the browser's
    /// address is the last one in `X-Forwarded-For`, which the proxy added.
    behind_proxy: bool,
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
/// http://localhost:8080), PORT (default 3000) and the app's Broker token.
pub async fn run(app: &'static AppInfo, pages: Router<AppContext>) -> anyhow::Result<()> {
    server::init_tracing();
    CURRENT_APP.set(app).ok();
    if let Ok(url) = env::var("HUB_URL") {
        HUB_URL.set(url).ok();
    }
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
        sign_ins: Arc::new(SignIns::default()),
        behind_proxy: env::var("BEHIND_PROXY").is_ok_and(|v| v == "true"),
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
        .route("/password", get(password_page).post(change_password))
        .fallback(|| async { PageError::NotFound })
        .layer(middleware::from_fn(same_origin_forms))
        .layer(middleware::from_fn_with_state(ctx.clone(), require_login));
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

/// The name and password in `Authorization: Basic …`. `None` when there's no such header
/// (a browser's first request, before it asks the user), `Some(None)` when it's garbled.
#[allow(clippy::type_complexity)]
fn basic_credentials(headers: &HeaderMap) -> Option<Option<(String, Zeroizing<Vec<u8>>)>> {
    let encoded = headers
        .get(AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Basic ")?;
    let Ok(decoded) = BASE64.decode(encoded.trim()).map(Zeroizing::new) else {
        return Some(None);
    };
    // Only the first colon separates: the password may contain more.
    let Some(colon) = decoded.iter().position(|&b| b == b':') else {
        return Some(None);
    };
    let Ok(name) = std::str::from_utf8(&decoded[..colon]) else {
        return Some(None);
    };
    Some(Some((
        name.to_string(),
        Zeroizing::new(decoded[colon + 1..].to_vec()),
    )))
}

/// The browser's address: the connection's, or with `behind_proxy` the last
/// `X-Forwarded-For` entry (added by the proxy itself; any earlier ones came from the
/// browser and could say anything).
pub fn client_address(request: &Request, behind_proxy: bool) -> Option<IpAddr> {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    if !behind_proxy {
        return peer;
    }
    let forwarded = request
        .headers()
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .next_back()
        .and_then(|ip| ip.trim().parse().ok());
    forwarded.or(peer)
}

async fn require_login(State(ctx): State<AppContext>, request: Request, next: Next) -> Response {
    let (name, password) = match basic_credentials(request.headers()) {
        Some(Some(credentials)) => credentials,
        Some(None) => {
            tracing::warn!(path = %request.uri().path(), "sign-in refused: garbled");
            return ask_to_sign_in();
        }
        None => return ask_to_sign_in(),
    };
    // A name that isn't valid can't be anyone's: refuse it without asking the Broker, and
    // never log it as typed.
    if !users::valid_name(&name) {
        tracing::warn!(path = %request.uri().path(), "sign-in refused: not a valid name");
        return ask_to_sign_in();
    }
    let Ok(password_text) = std::str::from_utf8(&password) else {
        return ask_to_sign_in();
    };
    let client = client_address(&request, ctx.behind_proxy);
    let role = match ctx.sign_ins.recall(&name, &password) {
        Some(role) => role,
        None => match ctx.broker.sign_in(&name, password_text, client).await {
            Ok(Some(who)) => {
                ctx.sign_ins.remember(&name, &password, who.role);
                who.role
            }
            Ok(None) => {
                tracing::warn!(path = %request.uri().path(), user = %name, "sign-in refused");
                return ask_to_sign_in();
            }
            // Not a prompt: the browser would just send the next guess.
            Err(BrokerError::TooManyAttempts(msg)) => {
                tracing::warn!(user = %name, client = ?client, "sign-in refused: {msg}");
                return PageError::TooManyAttempts(msg).into_response();
            }
            // The Broker can't be asked: say so, rather than asking for the password again.
            Err(e) => return PageError::from(e).into_response(),
        },
    };
    if ctx.app.admins_only && role != Role::Admin {
        tracing::warn!(user = %name, "refused: only admins may use {}", ctx.app.name);
        return PageError::AdminsOnly.into_response();
    }
    // Everything this request does (logs, Broker calls) is done as `name`.
    let span = tracing::info_span!("signed_in", user = %name);
    users::act_as(name.into(), next.run(request).instrument(span)).await
}

fn ask_to_sign_in() -> Response {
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

// ---- Changing your own password ----

#[derive(Template)]
#[template(path = "password.html")]
struct PasswordPage {
    app: &'static AppInfo,
    user: String,
    notice: Option<Notice>,
    min_len: usize,
}

#[derive(serde::Deserialize)]
struct PasswordForm {
    current_password: String,
    new_password: String,
    confirm_password: String,
}

fn password_view(ctx: &AppContext, notice: Option<Notice>) -> Result<Html<String>, PageError> {
    render(PasswordPage {
        app: ctx.app,
        user: users::acting_user()
            .map(|u| u.to_string())
            .unwrap_or_default(),
        notice,
        min_len: users::MIN_PASSWORD_LEN,
    })
}

async fn password_page(State(ctx): State<AppContext>) -> Result<Html<String>, PageError> {
    password_view(&ctx, None)
}

async fn change_password(
    State(ctx): State<AppContext>,
    Form(form): Form<PasswordForm>,
) -> Result<Html<String>, PageError> {
    let refuse = |msg: String| password_view(&ctx, Some(Notice::error(capitalize(&msg))));
    if form.new_password != form.confirm_password {
        return refuse("the new password and its confirmation don't match".into());
    }
    let me = users::acting_user().unwrap_or_default();
    if let Err(msg) = users::check_new_password(&me, &form.new_password) {
        return refuse(msg);
    }
    let change = PasswordChange {
        current_password: form.current_password,
        new_password: form.new_password,
    };
    match ctx.broker.change_password(&change).await {
        Ok(()) => {
            if let Some(user) = users::acting_user() {
                ctx.sign_ins.forget(&user);
            }
            password_view(
                &ctx,
                Some(Notice::info(
                    "Password changed. Your browser will ask you to sign in again: use the new one.",
                )),
            )
        }
        Err(BrokerError::Rejected(msg)) => refuse(msg),
        Err(e) => Err(e.into()),
    }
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
pub fn is_cross_origin(headers: &HeaderMap) -> bool {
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
    /// Signed in, but this app is for admins only.
    AdminsOnly,
    /// The Broker couldn't be reached or failed.
    Unavailable(String),
    /// Too many sign-in attempts; the message says how long to wait.
    TooManyAttempts(String),
    Internal,
}

impl From<BrokerError> for PageError {
    fn from(e: BrokerError) -> Self {
        match e {
            BrokerError::NotFound => PageError::NotFound,
            BrokerError::Rejected(msg) => PageError::BadRequest(msg),
            BrokerError::Unavailable(msg) => PageError::Unavailable(msg),
            BrokerError::TooManyAttempts(msg) => PageError::TooManyAttempts(msg),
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
            PageError::AdminsOnly => (
                StatusCode::FORBIDDEN,
                "Admins only",
                "Only admins may use this app. Ask an admin if you need a user changed."
                    .to_string(),
            ),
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
            PageError::TooManyAttempts(msg) => (
                StatusCode::TOO_MANY_REQUESTS,
                "Too many sign-in attempts",
                format!(
                    "{}. Then reload this page: your browser will ask for your name and \
                     password again.",
                    capitalize(&msg)
                ),
            ),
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
        let mut response = match page.render() {
            Ok(html) => (status, Html(html)).into_response(),
            Err(_) => (status, "error").into_response(),
        };
        if status == StatusCode::TOO_MANY_REQUESTS {
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("60"));
        }
        response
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
    fn finds_the_browsers_address() {
        let request = |forwarded: &[&str]| {
            let mut r = Request::builder().uri("/");
            for f in forwarded {
                r = r.header("x-forwarded-for", *f);
            }
            let mut r = r.body(axum::body::Body::empty()).unwrap();
            r.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 9], 4000))));
            r
        };
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        // Not behind a proxy: the header is the browser's to fake, so it's ignored.
        assert_eq!(
            client_address(&request(&["203.0.113.5"]), false),
            ip("10.0.0.9")
        );
        // Behind one: the proxy's own (last) entry, not the ones the browser sent.
        assert_eq!(
            client_address(&request(&["1.2.3.4, 203.0.113.5"]), true),
            ip("203.0.113.5")
        );
        assert_eq!(
            client_address(&request(&["1.2.3.4", "203.0.113.5"]), true),
            ip("203.0.113.5")
        );
        assert_eq!(client_address(&request(&[]), true), ip("10.0.0.9"));
        assert_eq!(client_address(&request(&["junk"]), true), ip("10.0.0.9"));
    }

    #[test]
    fn reads_basic_credentials() {
        let (name, pass) = basic_credentials(&basic("alice:pass:word"))
            .unwrap()
            .unwrap();
        assert_eq!(
            (name.as_str(), pass.as_slice()),
            ("alice", &b"pass:word"[..])
        );
        assert!(basic_credentials(&basic("no colon")).unwrap().is_none());
        assert!(
            basic_credentials(&headers(&[("authorization", "Basic !!!")]))
                .unwrap()
                .is_none()
        );
        assert!(basic_credentials(&headers(&[("authorization", "Bearer x")])).is_none());
        assert!(basic_credentials(&HeaderMap::new()).is_none());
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
