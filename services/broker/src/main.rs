//! Payment Broker: the only service that talks to the database. The web apps call its
//! JSON API to manage payment instructions (payments, transfers, disbursements; see
//! `instructions.rs`) and accounts (`accounts.rs`), and it reports its own health and its
//! database connection.

mod account_checks;
mod accounts;
mod error;
mod instructions;
mod summary;

use std::{
    env,
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use common::{
    broker::{BrokerStatus, DatabaseStatus},
    server::{self, VERSION},
};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    hostname: Arc<str>,
    /// Where we connect, without credentials, e.g. "db:5432/payments".
    db_target: Arc<str>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    server::init_tracing();

    let database_url = env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let options = PgConnectOptions::from_str(&database_url)?;
    let db_target = format!(
        "{}:{}/{}",
        options.get_host(),
        options.get_port(),
        options.get_database().unwrap_or("")
    );

    // Lazy: connections are opened on first use, so the Broker starts (and can report
    // "database down") even while Postgres is unavailable.
    let db = PgPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(3))
        .connect_lazy_with(options);
    tracing::info!("Broker starting, database at {db_target}");

    // Apply any new files in ./migrations (embedded at compile time). If the database
    // isn't reachable this fails and the Broker exits; Kubernetes restarts it.
    sqlx::migrate!("./migrations").run(&db).await?;
    tracing::info!("database migrations applied");

    let state = AppState {
        db,
        hostname: server::hostname().into(),
        db_target: db_target.into(),
    };

    let router = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/health/db", get(health_db))
        .route("/status", get(status))
        .merge(instructions::routes())
        .merge(accounts::routes())
        .merge(summary::routes())
        .with_state(state);

    server::serve(router, server::port_from_env(8080)).await
}

/// 200 if the database answers, 503 if not.
async fn health_db(State(s): State<AppState>) -> StatusCode {
    match sqlx::query("SELECT 1").execute(&s.db).await {
        Ok(_) => StatusCode::OK,
        Err(e) => {
            tracing::warn!("database health check failed: {e}");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

/// The Broker's identity and a live database check. Always 200: a database problem
/// is reported in the body, so callers can tell "Broker down" from "database down".
async fn status(State(s): State<AppState>) -> Json<BrokerStatus> {
    let started = Instant::now();
    let result = sqlx::query_scalar::<_, String>("SHOW server_version")
        .fetch_one(&s.db)
        .await;

    let database = match result {
        Ok(version) => DatabaseStatus {
            connected: true,
            target: s.db_target.to_string(),
            latency_ms: Some(started.elapsed().as_secs_f64() * 1000.0),
            server_version: Some(version),
            error: None,
        },
        Err(e) => {
            tracing::warn!("database check failed: {e}");
            DatabaseStatus {
                connected: false,
                target: s.db_target.to_string(),
                latency_ms: None,
                server_version: None,
                error: Some(e.to_string()),
            }
        }
    };

    Json(BrokerStatus {
        service: "broker".into(),
        version: VERSION.into(),
        hostname: s.hostname.to_string(),
        database,
    })
}
