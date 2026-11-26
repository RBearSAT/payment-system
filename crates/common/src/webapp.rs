//! The shell the Payment, Transfer and Account web apps run on.
//!
//! For now every app serves the same connectivity page (app → Broker → database),
//! styled and labelled per app. As each app gains its own pages, give it its own
//! router and templates and merge them in here.

use std::{env, sync::Arc, time::Instant};

use askama::Template;
use axum::{
    Json, Router,
    extract::State,
    http::{
        StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE},
    },
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::Serialize;

use crate::{
    broker::{BrokerClient, BrokerStatus},
    server::{self, VERSION},
};

/// What makes each web app different (for now, just its labels and colour theme).
pub struct AppInfo {
    /// Display name, e.g. "Payments".
    pub name: &'static str,
    /// Used for the CSS theme class, e.g. "payments".
    pub slug: &'static str,
    pub description: &'static str,
}

#[derive(Clone)]
struct WebState {
    app: &'static AppInfo,
    broker: BrokerClient,
    hostname: Arc<str>,
}

/// Start a web app: reads BROKER_URL (default http://localhost:8080) and PORT (default 3000).
pub async fn run(app: &'static AppInfo) -> anyhow::Result<()> {
    server::init_tracing();

    // In Kubernetes and Compose this is http://broker:8080 (the service name).
    let broker_url = env::var("BROKER_URL").unwrap_or_else(|_| "http://localhost:8080".into());
    let state = WebState {
        app,
        broker: BrokerClient::new(&broker_url)?,
        hostname: server::hostname().into(),
    };
    tracing::info!(
        "{} app starting, using the Broker at {broker_url}",
        app.name
    );

    let router = Router::new()
        .route("/", get(index))
        .route("/status", get(status_json))
        .route("/health", get(|| async { "ok" }))
        .route("/static/style.css", get(stylesheet))
        .with_state(state);

    server::serve(
        server::security_headers(router),
        server::port_from_env(3000),
    )
    .await
}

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

async fn check(s: &WebState) -> SystemStatus {
    let started = Instant::now();
    let result = s.broker.status().await;
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    let broker = match result {
        Ok(status) => BrokerLink {
            url: s.broker.base_url().to_string(),
            reachable: true,
            latency_ms: Some(elapsed_ms),
            error: None,
            status: Some(status),
        },
        Err(e) => {
            tracing::warn!("broker check failed: {e:#}");
            BrokerLink {
                url: s.broker.base_url().to_string(),
                reachable: false,
                latency_ms: None,
                error: Some(format!("{e:#}")),
                status: None,
            }
        }
    };

    SystemStatus {
        app: s.app.name,
        version: VERSION,
        hostname: s.hostname.to_string(),
        checked_at: chrono::Utc::now()
            .format("%Y-%m-%d %H:%M:%S UTC")
            .to_string(),
        broker,
    }
}

#[derive(Template)]
#[template(path = "status.html")]
struct StatusPage {
    app: &'static AppInfo,
    status: SystemStatus,
}

async fn index(State(s): State<WebState>) -> Response {
    let page = StatusPage {
        app: s.app,
        status: check(&s).await,
    };
    match page.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!("template error: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}

/// The same check as JSON, for curl and scripts.
async fn status_json(State(s): State<WebState>) -> Json<SystemStatus> {
    Json(check(&s).await)
}

/// The stylesheet is compiled into the binary, so there's no static folder to deploy.
async fn stylesheet() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "text/css; charset=utf-8"),
            // Re-check on every load (cheap), so CSS changes show up right away.
            (CACHE_CONTROL, "no-cache"),
        ],
        include_str!("../static/style.css"),
    )
}
