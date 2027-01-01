//! The shell every component (Funds Transfer, Account Management, Settlement, Money, …)
//! runs on.
//!
//! Each component lives under its own path on the Bank (`AppInfo::base`, e.g.
//! `/money/transfers`), and the Bank passes it every request under that path. The React
//! frontend (`frontend/`) draws every page; a component answers its JSON API under
//! `{base}/api` (see [`crate::webapi`]): its own endpoints, passed as a
//! [`Router<AppContext>`] to [`run_with_api`], plus the header (`/app`) and the live
//! connectivity check (`/connectivity`) for free. Besides that it serves `{base}/status`
//! (the check as JSON, for admins' scripts), anything else an app passes to [`run`] (e.g. its
//! home card's `summary.json`), the open `/health`, error pages and security headers.
//!
//! Everything but `/health` needs a session: the browser's `__Host-session` cookie,
//! checked with Identity (see [`crate::session`]). Who signed in goes to the Broker with
//! each call (their name and Identity's token), for its audit log. A write only works
//! when sent from the Bank's own pages: one from another site, or that doesn't say where
//! it's from, is refused (see [`is_cross_origin`]), so a page elsewhere can't use a
//! signed-in browser to create payments or write files.

use std::{
    env,
    net::{IpAddr, SocketAddr},
    sync::{Arc, OnceLock},
    time::Instant,
};

use axum::{
    Json, Router,
    extract::{ConnectInfo, Request, State},
    http::{
        HeaderMap, HeaderValue, Method, StatusCode,
        header::{HOST, ORIGIN, REFERER, RETRY_AFTER},
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use serde::Serialize;
use tracing::Instrument;
use zeroize::Zeroizing;

use crate::{
    broker::{BrokerClient, BrokerError, BrokerStatus},
    server::{self, VERSION},
    session::{self, Checked, SessionChecker},
    users::{self, Role},
    webapi,
};

/// What makes each web app different.
pub struct AppInfo {
    /// Display name, e.g. "Payments".
    pub name: &'static str,
    /// Used for the CSS theme class, e.g. "payments".
    pub slug: &'static str,
    /// Where it lives on the Bank, e.g. "/money/payments": every page is under it.
    pub base: &'static str,
    pub description: &'static str,
    /// The app's own header links, relative to `base` ("" is its home page;
    /// "Connectivity" is always added after them).
    pub nav: &'static [NavLink],
    /// The setting holding this app's Broker token, sent on every call (including the
    /// connectivity check): one of `INSTRUCTION_TOKEN`, `ACCOUNT_TOKEN`,
    /// `EXTERNAL_ACCOUNT_TOKEN`, `MONEY_TOKEN`, or `SETTLEMENT_TOKEN` for Settlement.
    pub broker_token: &'static str,
    /// Only admins may use it.
    pub admins_only: bool,
}

/// A function's headline numbers for its card on the Bank's home page: what its
/// `summary.json` answers (see the Bank's function list).
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct HomeSummary {
    pub lines: Vec<HomeLine>,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct HomeLine {
    pub label: String,
    pub value: String,
}

pub struct NavLink {
    pub label: &'static str,
    pub href: &'static str,
    /// Shown to admins only (the page's API refuses anyone else anyway).
    pub admin_only: bool,
}

/// Handed to every page handler: which app this is, and the Broker client.
#[derive(Clone)]
pub struct AppContext {
    pub app: &'static AppInfo,
    pub broker: BrokerClient,
    hostname: Arc<str>,
    sessions: Arc<SessionChecker>,
}

impl AppContext {
    pub(crate) fn sessions(&self) -> &SessionChecker {
        &self.sessions
    }
}

tokio::task_local! {
    /// The app whose route is answering: error pages have no request state, so this is
    /// how they show the right header when one process serves several apps.
    static CURRENT_APP: &'static AppInfo;
}

/// The process's first app, for anything answered outside every app's routes.
static FIRST_APP: OnceLock<&'static AppInfo> = OnceLock::new();

fn current_app() -> Option<&'static AppInfo> {
    CURRENT_APP
        .try_with(|app| *app)
        .ok()
        .or_else(|| FIRST_APP.get().copied())
}

/// This app's base path, for templates and redirects ("" outside an app).
pub fn base() -> &'static str {
    current_app().map_or("", |app| app.base)
}

/// One app a process serves: its pages under `app.base`, its JSON API under
/// `{base}/api` (see [`crate::webapi`]).
pub struct Served {
    pub app: &'static AppInfo,
    pub pages: Router<AppContext>,
    pub api: Router<AppContext>,
}

impl Served {
    /// An app that is only its JSON API.
    pub fn api(app: &'static AppInfo, api: Router<AppContext>) -> Self {
        Self {
            app,
            pages: Router::new(),
            api,
        }
    }
}

/// Start a web app with its own `pages` under `app.base`. Reads BROKER_URL (default
/// http://localhost:8080), PORT (default 3000), the app's Broker token, and IDENTITY_URL
/// and SESSION_CHECK_TOKEN for the session check.
pub async fn run(app: &'static AppInfo, pages: Router<AppContext>) -> anyhow::Result<()> {
    run_with_api(app, pages, Router::new()).await
}

/// An app that is only its JSON API (under `{base}/api`, see [`crate::webapi`]).
pub async fn run_api(app: &'static AppInfo, api: Router<AppContext>) -> anyhow::Result<()> {
    run_with_api(app, Router::new(), api).await
}

/// [`run`], plus the app's JSON API for the React frontend: `api`'s paths are under
/// `{base}/api` (see [`crate::webapi`]).
pub async fn run_with_api(
    app: &'static AppInfo,
    pages: Router<AppContext>,
    api: Router<AppContext>,
) -> anyhow::Result<()> {
    run_apps(vec![Served { app, pages, api }]).await
}

/// Several apps in one process, each under its own base with its own header and
/// `{base}/status`, sharing one Broker client and session check (so they must use the
/// same Broker token), and one `/health`.
pub async fn run_apps(apps: Vec<Served>) -> anyhow::Result<()> {
    server::init_tracing();
    let Some(first) = apps.first().map(|s| s.app) else {
        anyhow::bail!("no app to serve");
    };
    if let Some(other) = apps
        .iter()
        .find(|s| s.app.broker_token != first.broker_token)
    {
        anyhow::bail!(
            "{} and {} use different Broker tokens, so can't share a process",
            first.name,
            other.app.name
        );
    }
    FIRST_APP.set(first).ok();
    let token = env::var(first.broker_token).map_err(|_| {
        anyhow::anyhow!(
            "{} must be set (generate keys with `settlement-app keygen`)",
            first.broker_token
        )
    })?;
    let token = Some(Zeroizing::new(token.trim().to_string()));

    // In Kubernetes and Compose this is http://broker:8080 (the service name).
    let broker_url = env::var("BROKER_URL").unwrap_or_else(|_| "http://localhost:8080".into());
    let broker = BrokerClient::new(&broker_url, token)?;
    let hostname: Arc<str> = server::hostname().into();
    let sessions = Arc::new(SessionChecker::from_env()?);
    let names: Vec<&str> = apps.iter().map(|s| s.app.name).collect();
    tracing::info!(
        "{} starting, using the Broker at {broker_url}",
        names.join(", ")
    );

    let router = apps_router(
        apps.into_iter()
            .map(|s| {
                let ctx = AppContext {
                    app: s.app,
                    broker: broker.clone(),
                    hostname: hostname.clone(),
                    sessions: sessions.clone(),
                };
                (s, ctx)
            })
            .collect(),
    );

    server::serve(
        server::security_headers(router),
        server::port_from_env(3000),
    )
    .await
}

/// Everything an app serves: its own routes and `{base}/status` under `app.base`, behind
/// the session check (unknown paths included, so a 404 doesn't tell anyone what exists),
/// its JSON API under `{base}/api` (the same, in JSON), plus the open `/health`.
#[cfg(test)]
fn app_router(
    app: &'static AppInfo,
    pages: Router<AppContext>,
    api: Router<AppContext>,
    ctx: AppContext,
) -> Router {
    apps_router(vec![(Served { app, pages, api }, ctx)])
}

/// [`app_routes`] for each app, then the open `/health` and a 404 for anything else.
fn apps_router(apps: Vec<(Served, AppContext)>) -> Router {
    apps.into_iter()
        .fold(Router::new(), |router, (s, ctx)| {
            router.merge(app_routes(s, ctx))
        })
        .route("/health", get(|| async { "ok" }))
        .fallback(|| async { PageError::NotFound })
}

/// One app's routes, each answered with it as [`current_app`].
fn app_routes(s: Served, ctx: AppContext) -> Router {
    let Served { app, pages, api } = s;
    // Layers run outermost (last added) first: the cheap checks before Identity is asked.
    let api = api
        .route("/app", get(webapi::app_header))
        .route("/connectivity", get(connectivity_json))
        .fallback(|| async { webapi::ApiError::Page(PageError::NotFound) })
        .method_not_allowed_fallback(|| async { webapi::ApiError::MethodNotAllowed })
        .layer(middleware::from_fn_with_state(
            ctx.clone(),
            webapi::require_session,
        ))
        .layer(middleware::from_fn(webapi::json_writes))
        .layer(middleware::from_fn(webapi::same_origin))
        .layer(middleware::from_fn(webapi::own_errors))
        .layer(middleware::from_fn(webapi::no_store));
    let signed_in = pages
        .route("/status", get(status_json))
        .fallback(|| async { PageError::NotFound })
        .layer(middleware::from_fn(same_origin_forms))
        .layer(middleware::from_fn(own_errors))
        .layer(middleware::from_fn_with_state(ctx.clone(), require_session));
    let base = app.base;
    Router::new()
        .nest(&format!("{base}/api"), api)
        .nest(base, signed_in)
        // "/money/payments/" is the same page as "/money/payments".
        .route(
            &format!("{base}/"),
            get(move || async move { Redirect::permanent(base) }),
        )
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            CURRENT_APP.scope(app, next.run(request))
        }))
        .with_state(ctx)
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

// ---- Sessions ----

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

/// Let the request through only with a good session (checked with Identity), as that
/// person: their name and identity token go with every Broker call it makes.
async fn require_session(State(ctx): State<AppContext>, request: Request, next: Next) -> Response {
    // Every request asks Identity, so a session that has ended is not served from memory.
    let checked = match session::cookie_token(request.headers()) {
        Some(token) => ctx.sessions.check(&token).await,
        None => Checked::SignIn,
    };
    let who = match checked {
        Checked::Valid(who) => who,
        Checked::SignIn => return to_sign_in(ctx.app, &request),
        Checked::Unavailable(e) => {
            tracing::error!("can't check the session: {e}");
            return PageError::IdentityUnavailable.into_response();
        }
    };
    if ctx.app.admins_only && who.role != Role::Admin {
        tracing::warn!(user = %who.user, "refused: only admins may use {}", ctx.app.name);
        return PageError::AdminsOnly.into_response();
    }
    // Everything this request does (logs, Broker calls) is done as this person.
    let span = tracing::info_span!("signed_in", user = %who.user);
    users::act_as_verified(
        who.user.into(),
        who.role,
        who.token.into(),
        next.run(request).instrument(span),
    )
    .await
}

/// To sign in, and back. A page comes back to itself; a form sent without a session
/// isn't carried out, and comes back to the app's home page with a notice.
fn to_sign_in(app: &AppInfo, request: &Request) -> Response {
    if matches!(*request.method(), Method::GET | Method::HEAD) {
        // Inside the nested router the base is stripped from `uri()`; the original
        // (as the browser asked for it) is kept in the extensions.
        let uri = request
            .extensions()
            .get::<axum::extract::OriginalUri>()
            .map_or_else(|| request.uri().clone(), |o| o.0.clone());
        let back = uri.path_and_query().map_or(app.base, |p| p.as_str());
        session::sign_in_redirect(back, false)
    } else {
        session::sign_in_redirect(app.base, true)
    }
}

// ---- Cross-site forms ----

/// Refuse any request that changes something (anything but GET, HEAD, OPTIONS) unless
/// its headers show it came from our own pages.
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

/// Whether this request can't be shown to come from one of our own pages. Used on writes.
///
/// Browsers add `Sec-Fetch-Site` to every request; only `same-origin` (our own page)
/// and `none` (typed in, or a bookmark) are ours. `same-site` is refused too: on
/// `*.localhost` every app is the same site as the others. Older browsers send only
/// `Origin`, which must then be this host; some left even that off a form sent to their
/// own site, and then `Referer` must be this host (our pages' `Referrer-Policy` sends it
/// to ourselves).
///
/// A request with none of the three is refused. Being signed in is no defence where it
/// matters most: a forged sign-in or sign-out needs no session. A script that posts here
/// must send `Origin`.
pub fn is_cross_origin(headers: &HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return !matches!(site.as_bytes(), b"same-origin" | b"none");
    }
    let Some(from) = headers.get(ORIGIN).or_else(|| headers.get(REFERER)) else {
        return true;
    };
    // "http://payments.localhost/page?x" → "payments.localhost". "null" (sandboxed or
    // privacy-sensitive pages) has no host, so it never matches.
    let from_host = from
        .to_str()
        .ok()
        .and_then(|o| o.split_once("://"))
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next());
    let host = headers.get(HOST).and_then(|h| h.to_str().ok());
    match (from_host, host) {
        (Some(o), Some(h)) => !o.eq_ignore_ascii_case(h),
        _ => true,
    }
}

// ---- Error pages ----

/// [`webapi::own_errors`], for pages.
async fn own_errors(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let response = next.run(request).await;
    match webapi::framework_error(&response) {
        Some(status) => {
            tracing::warn!(%path, status = status.as_u16(), "request not understood");
            PageError::from_framework(status).into_response()
        }
        None => response,
    }
}

/// Returned by page handlers; becomes an HTML error page in the shared layout.
#[derive(Debug)]
pub enum PageError {
    NotFound,
    /// Bad input; the message is shown to the user.
    BadRequest(String),
    /// More than the server takes in one request.
    TooLarge,
    /// A form sent from another site.
    Forbidden,
    /// Signed in, but this app is for admins only.
    AdminsOnly,
    /// Identity couldn't be asked whether the browser is signed in.
    IdentityUnavailable,
    /// The Broker couldn't be reached or failed.
    Unavailable(String),
    /// Too many sign-in attempts; the message says how long to wait.
    TooManyAttempts(String),
    /// Too many payments started; the message says how long to wait.
    TooFast(String),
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

/// All that's said about a request that couldn't be read.
pub const NOT_UNDERSTOOD: &str =
    "That request couldn't be read: something in it is missing, repeated or of the wrong kind.";

/// What a [`PageError`] says, as a page or as JSON ([`crate::webapi::ApiError`]).
pub(crate) struct Described {
    pub status: StatusCode,
    /// For code: "not_found", "bad_request", …
    pub code: &'static str,
    pub title: &'static str,
    pub message: String,
}

impl PageError {
    /// What to say in place of an error the framework wrote ([`webapi::framework_error`]).
    /// A 422 (JSON, but not the right fields) is a 400 like any other bad input.
    pub(crate) fn from_framework(status: StatusCode) -> Self {
        if status == StatusCode::PAYLOAD_TOO_LARGE {
            Self::TooLarge
        } else if status.is_server_error() {
            Self::Internal
        } else {
            Self::BadRequest(NOT_UNDERSTOOD.into())
        }
    }

    /// Its status, code, title and message. Details meant only for the log are logged
    /// here, so call it once per answer.
    pub(crate) fn describe(self) -> Described {
        let (status, code, title, message) = match self {
            PageError::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "Not found",
                "That page or record doesn't exist.".to_string(),
            ),
            PageError::BadRequest(msg) => {
                (StatusCode::BAD_REQUEST, "bad_request", "Can't do that", msg)
            }
            PageError::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "Too large",
                "That's more than can be sent at once.".to_string(),
            ),
            PageError::AdminsOnly => (
                StatusCode::FORBIDDEN,
                "admins_only",
                "Admins only",
                "Only admins may use this. Ask an admin if you need a user changed.".to_string(),
            ),
            PageError::IdentityUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "identity_unavailable",
                "Can't check your sign-in",
                "Identity isn't responding, so this page can't tell whether you're signed in. \
                 Try again shortly."
                    .to_string(),
            ),
            PageError::Forbidden => (
                StatusCode::FORBIDDEN,
                "forbidden",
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
                    "unavailable",
                    "Service unavailable",
                    "The Payment Broker isn't responding. Try again shortly, or check the \
                     Connectivity page."
                        .to_string(),
                )
            }
            PageError::TooManyAttempts(msg) => (
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_attempts",
                "Too many sign-in attempts",
                format!("{}.", capitalize(&msg)),
            ),
            PageError::TooFast(msg) => (
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "Too many requests",
                format!("{}.", capitalize(&msg)),
            ),
            PageError::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Something went wrong",
                "An unexpected error occurred. It has been logged.".to_string(),
            ),
        };
        Described {
            status,
            code,
            title,
            message,
        }
    }
}

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        let Described {
            status,
            title,
            message,
            ..
        } = self.describe();
        let Some(app) = current_app() else {
            return (status, message).into_response();
        };
        let page = crate::html::error_page(
            status.as_u16(),
            title,
            &message,
            app.slug,
            Some(app.name),
            (app.base, app.name),
        );
        let mut response = (status, Html(page)).into_response();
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

/// The same check for the React frontend (`{base}/api/connectivity`): in full for admins,
/// only which hops are up for anyone else.
async fn connectivity_json(State(ctx): State<AppContext>) -> Json<webapi::Connectivity> {
    let full: webapi::Connectivity = check(&ctx).await.into();
    Json(if users::acting_is_admin() {
        full
    } else {
        full.without_details()
    })
}

impl From<SystemStatus> for webapi::Connectivity {
    fn from(s: SystemStatus) -> Self {
        let database = webapi::DatabaseHop {
            state: s.database_state().into(),
            target: s.broker.status.as_ref().map(|b| b.database.target.clone()),
            server_version: s
                .broker
                .status
                .as_ref()
                .and_then(|b| b.database.server_version.clone()),
            latency_ms: s.broker.status.as_ref().and_then(|b| b.database.latency_ms),
            error: s
                .broker
                .status
                .as_ref()
                .and_then(|b| b.database.error.clone()),
        };
        let (hostname, version) = match &s.broker.status {
            Some(b) => (Some(b.hostname.clone()), Some(b.version.clone())),
            None => (None, None),
        };
        webapi::Connectivity {
            app: webapi::AppHop {
                name: s.app.into(),
                hostname: Some(s.hostname),
                version: Some(s.version.into()),
            },
            broker: webapi::BrokerHop {
                url: Some(s.broker.url),
                reachable: s.broker.reachable,
                hostname,
                version,
                latency_ms: s.broker.latency_ms,
                error: s.broker.error,
            },
            database,
            checked_at: s.checked_at,
        }
    }
}

/// The same check as JSON, for curl and scripts. Admins only: it names hosts, versions
/// and what went wrong.
async fn status_json(State(ctx): State<AppContext>) -> Result<Json<SystemStatus>, PageError> {
    if !users::acting_is_admin() {
        return Err(PageError::AdminsOnly);
    }
    Ok(Json(check(&ctx).await))
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    static TEST_APP: AppInfo = AppInfo {
        name: "Payments",
        slug: "payments",
        base: "/money/payments",
        description: "",
        nav: &[],
        broker_token: "INSTRUCTION_TOKEN",
        admins_only: false,
    };

    static OTHER_APP: AppInfo = AppInfo {
        name: "Bills",
        slug: "bills",
        base: "/money/bills",
        description: "",
        nav: &[],
        broker_token: "INSTRUCTION_TOKEN",
        admins_only: false,
    };

    fn test_ctx(app: &'static AppInfo) -> AppContext {
        AppContext {
            app,
            broker: BrokerClient::new("http://127.0.0.1:9", None).unwrap(),
            hostname: "test".into(),
            sessions: Arc::new(SessionChecker::new("http://127.0.0.1:9", &"x".repeat(43)).unwrap()),
        }
    }

    /// Several apps in one process: each answers under its own base, as itself.
    #[tokio::test]
    async fn one_process_serves_each_app_under_its_own_base() {
        let router = apps_router(vec![
            (Served::api(&TEST_APP, Router::new()), test_ctx(&TEST_APP)),
            (Served::api(&OTHER_APP, Router::new()), test_ctx(&OTHER_APP)),
        ]);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        crate::server::install_crypto();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let get = |path: &'static str| {
            let client = client.clone();
            async move {
                let r = client
                    .get(format!("http://{addr}{path}"))
                    .send()
                    .await
                    .unwrap();
                let location = r
                    .headers()
                    .get("location")
                    .map(|v| v.to_str().unwrap().to_string());
                (r.status().as_u16(), location)
            }
        };
        assert_eq!(
            get("/money/bills/status").await,
            (
                303,
                Some("/identity/sign-in?return=/money/bills/status".into())
            )
        );
        assert_eq!(
            get("/money/payments/status").await,
            (
                303,
                Some("/identity/sign-in?return=/money/payments/status".into())
            )
        );
        assert_eq!(get("/money/bills/").await.0, 308);
        assert_eq!(get("/health").await, (200, None));
    }

    /// The app answering is the one error pages and `base()` speak for.
    #[tokio::test]
    async fn base_is_the_answering_app_s() {
        FIRST_APP.set(&TEST_APP).ok();
        assert_eq!(base(), "/money/payments");
        assert_eq!(
            CURRENT_APP.scope(&OTHER_APP, async { base() }).await,
            "/money/bills"
        );
    }

    /// Without a session, a page under the base goes to sign in and comes back to the
    /// whole path, base included (the nested router sees it without the base).
    #[tokio::test]
    async fn sign_in_comes_back_to_the_whole_path() {
        let ctx = AppContext {
            app: &TEST_APP,
            broker: BrokerClient::new("http://127.0.0.1:9", None).unwrap(),
            hostname: "test".into(),
            sessions: Arc::new(SessionChecker::new("http://127.0.0.1:9", &"x".repeat(43)).unwrap()),
        };
        let router = app_router(
            &TEST_APP,
            Router::new().route("/", get(|| async { "page" })),
            Router::new(),
            ctx,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        crate::server::install_crypto();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let location = |path: &'static str| {
            let client = client.clone();
            async move {
                let r = client
                    .get(format!("http://{addr}{path}"))
                    .send()
                    .await
                    .unwrap();
                (
                    r.status().as_u16(),
                    r.headers()
                        .get("location")
                        .map(|v| v.to_str().unwrap().to_string()),
                )
            }
        };
        assert_eq!(
            location("/money/payments?status=pending").await,
            (
                303,
                Some("/identity/sign-in?return=/money/payments%3Fstatus%3Dpending".into())
            )
        );
        assert_eq!(
            location("/money/payments/connectivity").await,
            (
                303,
                Some("/identity/sign-in?return=/money/payments/connectivity".into())
            )
        );
        assert_eq!(location("/health").await, (200, None));
        assert_eq!(location("/money/payments/").await.0, 308);

        // The API: JSON, never a redirect, never kept by the browser.
        let api = |method: &'static str, path: &'static str, headers: &[(&str, &str)]| {
            let client = client.clone();
            let headers: Vec<(String, String)> = headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            async move {
                let mut r = client.request(method.parse().unwrap(), format!("http://{addr}{path}"));
                for (k, v) in headers {
                    r = r.header(k, v);
                }
                let r = r.send().await.unwrap();
                let status = r.status().as_u16();
                let cache = r.headers()["cache-control"].to_str().unwrap().to_string();
                let body: serde_json::Value = r.json().await.unwrap();
                (status, body["error"].as_str().unwrap().to_string(), cache)
            }
        };
        let json = [
            ("content-type", "application/json"),
            ("sec-fetch-site", "same-origin"),
        ];
        for path in [
            "/money/payments/api/app",
            "/money/payments/api",
            "/money/payments/api/no-such-thing",
        ] {
            assert_eq!(
                api("GET", path, &[]).await,
                (401, "sign_in".into(), "no-store".into()),
                "{path}"
            );
        }
        assert_eq!(api("POST", "/money/payments/api/x", &json).await.0, 401);
        // Checked before the session: a form, or a request from another site.
        assert_eq!(
            api(
                "POST",
                "/money/payments/api/x",
                &[
                    ("content-type", "application/x-www-form-urlencoded"),
                    ("sec-fetch-site", "same-origin")
                ]
            )
            .await,
            (415, "json_only".into(), "no-store".into())
        );
        assert_eq!(
            api(
                "POST",
                "/money/payments/api/x",
                &[
                    ("content-type", "application/json"),
                    ("sec-fetch-site", "cross-site")
                ]
            )
            .await
            .1,
            "forbidden"
        );
        // A page called "api…" is still a page.
        assert_eq!(location("/money/payments/apiary").await.0, 303);
    }

    /// What a handler can't take is refused in our words, not the framework's (which name
    /// Rust types and quote what was sent).
    #[tokio::test]
    async fn unreadable_requests_get_our_own_errors() {
        use axum::{
            Form, Json,
            body::{Body, to_bytes},
            extract::{Path, Query},
            http::header::CONTENT_TYPE,
            routing::post,
        };
        use tower::ServiceExt;

        #[derive(serde::Deserialize)]
        struct Wanted {
            #[allow(dead_code)]
            limit: u8,
        }
        let routes = || {
            Router::new()
                .route("/json", post(|_: Json<Wanted>| async { "ok" }))
                .route("/form", post(|_: Form<Wanted>| async { "ok" }))
                .route("/query", get(|_: Query<Wanted>| async { "ok" }))
                .route("/id/{id}", get(|_: Path<i64>| async { "ok" }))
        };
        let api = routes().layer(middleware::from_fn(webapi::own_errors));
        let pages = routes().layer(middleware::from_fn(own_errors));
        let (json, form) = ("application/json", "application/x-www-form-urlencoded");
        let big = format!("{{\"limit\": \"{}\"}}", "9".repeat(3 << 20));
        let cases = [
            ("POST", "/json", json, r#"{"limit": "secret-4111"}"#, 400),
            ("POST", "/json", json, "{}", 400),
            ("POST", "/json", json, "{nonsense", 400),
            ("POST", "/json", json, big.as_str(), 413),
            ("POST", "/form", form, "limit=1&limit=2", 400),
            ("POST", "/form", form, "limit=secret-4111", 400),
            ("GET", "/query?limit=secret-4111", json, "", 400),
            ("GET", "/id/secret-4111", json, "", 400),
        ];
        for (method, path, content_type, body, want) in cases {
            for (router, is_api) in [(&api, true), (&pages, false)] {
                let request = Request::builder()
                    .method(method)
                    .uri(path)
                    .header(CONTENT_TYPE, content_type)
                    .body(Body::from(body.to_string()))
                    .unwrap();
                let r = router.clone().oneshot(request).await.unwrap();
                assert_eq!(r.status().as_u16(), want, "{method} {path}");
                let bytes = to_bytes(r.into_body(), 1 << 20).await.unwrap();
                let text = String::from_utf8(bytes.to_vec()).unwrap();
                for leak in [
                    "deserialize",
                    "secret-4111",
                    "u8",
                    "i64",
                    "line 1",
                    "duplicate",
                ] {
                    assert!(!text.contains(leak), "{method} {path}: {text}");
                }
                if is_api {
                    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                    let code = if want == 413 {
                        "too_large"
                    } else {
                        "bad_request"
                    };
                    assert_eq!(v["error"], code, "{method} {path}");
                }
            }
        }
        // What a handler takes, and its own errors, pass through.
        let fine = Request::builder()
            .uri("/query?limit=3")
            .body(Body::empty())
            .unwrap();
        assert_eq!(api.oneshot(fine).await.unwrap().status(), 200);
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_static(v));
        }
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
        // No Origin either: Referer must be this host.
        let referer = |url| headers(&[("referer", url), ("host", "bank.home.arpa")]);
        for ours in [
            "https://bank.home.arpa/identity/sign-in?return=/",
            "https://bank.home.arpa",
        ] {
            assert!(!is_cross_origin(&referer(ours)), "{ours}");
        }
        for theirs in [
            "https://evil.com/attack.html",
            "https://evil.com/bank.home.arpa",
            "https://evil.com?https://bank.home.arpa/",
            "https://bank.home.arpa.evil.com/",
            "https://bank.home.arpa@evil.com/",
            "https://bank.home.arpa:8443/",
            "about:blank",
            "",
        ] {
            assert!(is_cross_origin(&referer(theirs)), "{theirs}");
        }
        // Origin decides when both are there.
        assert!(is_cross_origin(&headers(&[
            ("origin", "https://evil.com"),
            ("referer", "https://bank.home.arpa/"),
            ("host", "bank.home.arpa"),
        ])));
        // None of them: nothing shows it's ours.
        assert!(is_cross_origin(&headers(&[("host", "localhost")])));
    }
}
