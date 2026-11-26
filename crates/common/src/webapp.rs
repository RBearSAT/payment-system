//! The shell every web app (Payments, Transfers, Accounts, Settlement, Money) runs on.
//!
//! Every app gets, for free: the shared layout (`templates/base.html`) with a header
//! and nav, the connectivity page at `/connectivity` (app → Broker → database), the
//! stylesheet, `/health`, error pages and security headers. Each app passes in its own
//! pages as a [`Router<AppContext>`] when it calls [`run`].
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
    extract::State,
    http::{
        StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE},
    },
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use serde::Serialize;

use crate::{
    broker::{BrokerClient, BrokerError, BrokerStatus},
    server::{self, VERSION},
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
/// http://localhost:8080) and PORT (default 3000).
pub async fn run(app: &'static AppInfo, pages: Router<AppContext>) -> anyhow::Result<()> {
    server::init_tracing();
    CURRENT_APP.set(app).ok();
    if let Ok(url) = env::var("HUB_URL") {
        HUB_URL.set(url).ok();
    }

    // In Kubernetes and Compose this is http://broker:8080 (the service name).
    let broker_url = env::var("BROKER_URL").unwrap_or_else(|_| "http://localhost:8080".into());
    let ctx = AppContext {
        app,
        broker: BrokerClient::new(&broker_url)?,
        hostname: server::hostname().into(),
    };
    tracing::info!(
        "{} app starting, using the Broker at {broker_url}",
        app.name
    );

    let router = pages
        .route("/connectivity", get(connectivity))
        .route("/status", get(status_json))
        .route("/health", get(|| async { "ok" }))
        .route("/static/style.css", get(stylesheet))
        .fallback(|| async { PageError::NotFound })
        .with_state(ctx);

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

// ---- Error pages ----

/// Returned by page handlers; becomes an HTML error page in the shared layout.
#[derive(Debug)]
pub enum PageError {
    NotFound,
    /// Bad input; the message is shown to the user.
    BadRequest(String),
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
