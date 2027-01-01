//! Payment Broker: the only service that talks to the database. The web apps call its
//! JSON API to manage payment instructions (payments, transfers, disbursements; see
//! `instructions.rs`) and accounts (`accounts.rs`); the Settlement app claims batches of
//! instructions to send to the banks (`settlement.rs`). It also reports its own health
//! and its database connection.
//!
//! Keys (see `settlement-app keygen`): `SEAL_PUBLIC_KEY` seals account numbers (the
//! Broker can't open them), `FINGERPRINT_KEY` spots duplicate accounts (and, during a
//! rotation, `FINGERPRINT_KEY_OLD` the key the stored fingerprints still use: see
//! `fingerprint_key.rs` and `rotation.rs`), and one token per caller:
//! `INSTRUCTION_TOKEN`, `ACCOUNT_TOKEN`, `EXTERNAL_ACCOUNT_TOKEN`, `MONEY_TOKEN` and
//! `SETTLEMENT_TOKEN`. See `auth.rs` for what each may do. `IDENTITY_PUBLIC_KEY` (from
//! `identity keygen`) checks the identity tokens the components send for the person signed in.

mod account_checks;
mod accounts;
mod audit;
mod auth;
mod billers;
mod bindings;
mod certificates;
mod database;
mod deposit_days;
mod dormancy;
mod error;
mod fingerprint_key;
mod fx;
mod gl;
mod instructions;
mod ledger;
mod notices;
mod products;
mod rotation;
mod sending;
mod settlement;
mod statements;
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
use sealing::{Fingerprinter, SealingKey};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use zeroize::Zeroizing;

/// The Broker's keys. It has the public sealing key only: it can seal account numbers
/// but never open them.
pub struct Keys {
    pub sealing: SealingKey,
    pub fingerprints: Fingerprinter,
    /// `FINGERPRINT_KEY_LOST`: the id of a fingerprint key lost for good, which the stored
    /// fingerprints use until they're recovered (see fingerprint_key.rs).
    pub fingerprint_lost: Option<String>,
    /// Binds what files are made from (see bindings.rs), with `BINDING_KEY_OLD` during a
    /// change of key.
    pub binder: sealing::Binder,
    /// Each with the one it's replacing, during a change (`*_OLD`).
    pub settlement_token: common::shared_token::SharedToken,
    pub instruction_token: common::shared_token::SharedToken,
    pub account_token: common::shared_token::SharedToken,
    pub external_account_token: common::shared_token::SharedToken,
    pub money_token: common::shared_token::SharedToken,
    /// Checks Identity's tokens: who is signed in, in Identity's own words.
    pub identity: common::identity_token::Verifier,
}

impl Keys {
    fn from_env() -> anyhow::Result<Self> {
        let var = |name: &str| {
            env::var(name).map(Zeroizing::new).map_err(|_| {
                anyhow::anyhow!("{name} must be set (generate keys with `settlement-app keygen`)")
            })
        };
        let token = |name: &str| {
            var(name)?;
            common::shared_token::SharedToken::from_env(name)
        };
        let settlement_token = token("SETTLEMENT_TOKEN")?;
        let instruction_token = token("INSTRUCTION_TOKEN")?;
        let account_token = token("ACCOUNT_TOKEN")?;
        let external_account_token = token("EXTERNAL_ACCOUNT_TOKEN")?;
        let money_token = token("MONEY_TOKEN")?;
        let callers = [
            &settlement_token,
            &instruction_token,
            &account_token,
            &external_account_token,
            &money_token,
        ];
        for (i, left) in callers.iter().enumerate() {
            for right in callers.iter().skip(i + 1) {
                if left.overlaps(right) {
                    anyhow::bail!(
                        "{} and {} (and their *_OLD) must be different",
                        left.name(),
                        right.name()
                    );
                }
            }
        }
        for t in callers {
            if t.retired() > 0 {
                tracing::info!(
                    token = t.name(),
                    retired = t.retired(),
                    "token change: the one it replaces is accepted too, until {}_OLD is removed",
                    t.name()
                );
            }
        }
        Ok(Self {
            sealing: SealingKey::from_base64(&var("SEAL_PUBLIC_KEY")?)?,
            fingerprints: Fingerprinter::from_base64(&var("FINGERPRINT_KEY")?)?
                .with_retired(retired_fingerprint_keys()?),
            fingerprint_lost: env::var("FINGERPRINT_KEY_LOST")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
            binder: sealing::Binder::from_env().map_err(|e| anyhow::anyhow!(e))?,
            settlement_token,
            instruction_token,
            account_token,
            external_account_token,
            money_token,
            identity: common::identity_token::Verifier::from_base64(
                &var("IDENTITY_PUBLIC_KEY").map_err(|_| {
                    anyhow::anyhow!("IDENTITY_PUBLIC_KEY must be set (from `identity keygen`)")
                })?,
                common::identity_token::BROKER,
            )?,
        })
    }
}

/// `FINGERPRINT_KEY_OLD`, while a rotation is under way: one key, or several separated by
/// commas (oldest last). Empty or unset: none.
fn retired_fingerprint_keys() -> anyhow::Result<Vec<Fingerprinter>> {
    let Ok(text) = env::var("FINGERPRINT_KEY_OLD").map(Zeroizing::new) else {
        return Ok(Vec::new());
    };
    text.split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(|k| {
            Fingerprinter::from_base64(k)
                .map_err(|_| anyhow::anyhow!("FINGERPRINT_KEY_OLD isn't a valid key"))
        })
        .collect()
}

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub keys: Arc<Keys>,
    /// The Bank's routing number and card BIN: its own numbers are issued under them.
    pub bank: Arc<common::bank_identity::BankIdentity>,
    /// Quotes and payments abroad, through the correspondent bank.
    pub fx: Arc<fx::FxSettings>,
    hostname: Arc<str>,
    /// Where we connect, without credentials, e.g. "db:5432/payments".
    db_target: Arc<str>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    server::init_tracing();

    let database_url =
        env::var("DATABASE_URL").map_err(|_| anyhow::anyhow!("DATABASE_URL must be set"))?;
    // Postgres only takes TLS connections (see db/pg_hba.conf); verify-full also checks
    // it's really our database (the certificate from `settlement-app certgen`).
    if !database_url
        .to_ascii_lowercase()
        .contains("sslmode=verify-full")
    {
        tracing::warn!(
            "DATABASE_URL doesn't set sslmode=verify-full: the database's certificate isn't checked"
        );
    }
    let options = PgConnectOptions::from_str(&database_url)?;

    // `broker migrate`: as the admin, apply the migrations and set up the `broker` role,
    // then exit (see database.rs).
    if env::args().nth(1).as_deref() == Some("migrate") {
        let password = env::var("BROKER_DB_PASSWORD").map_err(|_| {
            anyhow::anyhow!("BROKER_DB_PASSWORD must be set: the password for the broker role")
        })?;
        // Who owns the accounts and instructions from before owners (see the owners
        // migration): only needed when there are some.
        let options = match env::var("EXISTING_DATA_OWNER") {
            Ok(owner) if !owner.trim().is_empty() => {
                let owner = owner.trim();
                if !common::users::valid_name(owner) {
                    anyhow::bail!("EXISTING_DATA_OWNER isn't a valid user name");
                }
                options.options([("payments.existing_owner", owner)])
            }
            _ => options,
        };
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        return database::migrate(&admin, password.trim()).await;
    }

    // People are Identity's now: say where to go rather than starting a Broker.
    if env::args().nth(1).as_deref() == Some("add-admin") {
        anyhow::bail!(
            "the Broker no longer keeps users: add the first admin with `identity add-admin <name>`"
        );
    }

    let keys = Arc::new(Keys::from_env()?);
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

    // `broker migrate` has applied the migrations; check it did, and that this login can't
    // administer the database. If the database isn't reachable this fails and the Broker
    // exits; Kubernetes restarts it.
    database::check_runtime(&db).await?;
    // The key the stored fingerprints use: without it, don't start.
    let active =
        fingerprint_key::settle(&db, &keys.fingerprints, keys.fingerprint_lost.as_deref()).await?;
    tracing::info!(
        fingerprint_key = %active,
        seal_key = %keys.sealing.key_id_hex(),
        binding_key = %keys.binder.key_id_hex(),
        "keys in use"
    );
    // Bind what's from before bindings (once), and move bindings to a new key.
    bindings::backfill(&db, &keys.binder)
        .await
        .map_err(|e| anyhow::anyhow!("binding what's from before bindings failed: {e}"))?;
    bindings::rebind_retired(&db, &keys.binder)
        .await
        .map_err(|e| anyhow::anyhow!("binding again with the new BINDING_KEY failed: {e}"))?;

    let bank = common::bank_identity::BankIdentity::from_env()?;
    tracing::info!(routing = %bank.routing_number, bin = %bank.card_bin, "the Bank's identity");
    let state = AppState {
        db,
        keys,
        bank: Arc::new(bank),
        fx: Arc::new(fx::FxSettings::from_env()?),
        hostname: server::hostname().into(),
        db_target: db_target.into(),
    };

    // Development only: mock billers in an empty directory (see billers.rs).
    if env::var("SEED_BILLERS").is_ok_and(|v| v.trim() == "true") {
        billers::seed(&state)
            .await
            .map_err(|e| anyhow::anyhow!("seeding the billers failed: {e}"))?;
    }

    // Book transfers are posted on their payment date (see sending.rs).
    let book_every: u64 = match env::var("BOOK_POST_SECONDS") {
        Ok(v) if !v.trim().is_empty() => {
            v.trim()
                .parse()
                .ok()
                .filter(|n| (1..=3600).contains(n))
                .ok_or_else(|| anyhow::anyhow!("BOOK_POST_SECONDS must be 1-3600"))?
        }
        _ => sending::DEFAULT_BOOK_SECONDS,
    };
    tokio::spawn(sending::run_books(
        state.clone(),
        Duration::from_secs(book_every),
    ));

    // Each day that's over is closed: deposit interest and monthly fees (deposit_days.rs).
    let close_every: u64 = match env::var("DAY_CLOSE_SECONDS") {
        Ok(v) if !v.trim().is_empty() => {
            v.trim()
                .parse()
                .ok()
                .filter(|n| (1..=3600).contains(n))
                .ok_or_else(|| anyhow::anyhow!("DAY_CLOSE_SECONDS must be 1-3600"))?
        }
        _ => deposit_days::DEFAULT_CLOSE_SECONDS,
    };
    tokio::spawn(deposit_days::run(
        state.clone(),
        Duration::from_secs(close_every),
    ));

    let router = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/health/db", get(health_db))
        // Identity and database details: for callers with a token, not anyone who can
        // reach the port.
        .merge(Router::new().route("/status", get(status)).route_layer(
            axum::middleware::from_fn_with_state(state.clone(), auth::any_caller),
        ))
        .merge(instructions::routes(state.clone()))
        .merge(fx::routes(state.clone()))
        .merge(accounts::routes(state.clone()))
        .merge(ledger::routes(state.clone()))
        .merge(products::routes(state.clone()))
        .merge(certificates::routes(state.clone()))
        .merge(deposit_days::routes(state.clone()))
        .merge(dormancy::routes(state.clone()))
        .merge(notices::routes(state.clone()))
        .merge(statements::routes(state.clone()))
        .merge(gl::routes(state.clone()))
        .merge(billers::routes(state.clone()))
        .merge(summary::routes(state.clone()))
        .merge(audit::routes(state.clone()))
        .merge(settlement::routes(state.clone()))
        .layer(axum::middleware::from_fn(error::own_errors))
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

/// A short, safe description of why the database check failed.
fn database_problem(e: &sqlx::Error) -> &'static str {
    match e {
        sqlx::Error::PoolTimedOut | sqlx::Error::Io(_) => "the database isn't answering",
        sqlx::Error::Tls(_) => "the database's TLS connection failed",
        sqlx::Error::Database(_) => "the database refused the check",
        _ => "the database check failed",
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
            // The full error (it can name hosts, users and certificate problems) goes to
            // the log only; callers get its kind.
            tracing::warn!("database check failed: {e}");
            DatabaseStatus {
                connected: false,
                target: s.db_target.to_string(),
                latency_ms: None,
                server_version: None,
                error: Some(database_problem(&e).into()),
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
