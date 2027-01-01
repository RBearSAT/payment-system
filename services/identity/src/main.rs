//! Identity: who may sign in to the Bank, and who is signed in.
//!
//! It owns the users and their sessions, in a database of its own (see `database.rs`),
//! and is the only service that sets or clears the session cookie. Its pages live under
//! `/identity`: sign-in and sign-out, your own account (password, sessions), and the
//! users admin page. Other components ask it whether a session is good at
//! `POST /internal/sessions/validate` (see `internal.rs`), and get back an identity
//! token, signed with Identity's private key, to pass to the Broker.
//!
//! Commands:
//!
//! - `identity keygen`: print a fresh set of Identity's keys and passwords.
//! - `identity migrate`: as the database admin, set up Identity's database and role and
//!   copy the users from the Broker's database.
//! - `identity add-admin <name>`: create an admin (the first one), password typed twice;
//!   prints the setup code for their authenticator app.
//! - `identity setup-code <name>`: reset `name`'s authenticator app (ending their
//!   sessions) and print a new setup code: for an admin who can't sign in.
//! - `identity test-account <name>`: add a user who signs in with a password alone, no
//!   code, strictly for testing; prints its random password. Never an admin.
//! - no command: serve.
//!
//! Settings: `DATABASE_URL` (Identity's role, or the admin's for `migrate`),
//! `IDENTITY_DB_PASSWORD` (`migrate`), `IDENTITY_SIGNING_KEY`, `IDENTITY_TOTP_KEY` (seals
//! the authenticator secrets in the database), `SESSION_CHECK_TOKEN` (what components send
//! to validate a session), `BEHIND_PROXY`, `RETURN_PREFIXES`, `PORT`,
//! `TLS_CERT` / `TLS_KEY`.

mod api;
mod audit;
mod database;
mod internal;
mod limits;
mod mfa;
mod passwords;
mod pending;
mod sessions;
mod users;
mod web;

use std::{env, io::IsTerminal, str::FromStr, sync::Arc, time::Duration};

use axum::{Router, extract::State, http::StatusCode, routing::get};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use common::shared_token::SharedToken;
use common::{
    identity_token::{self, Signer},
    server,
    users::{self as user_rules, Role, valid_name},
};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub signer: Arc<Signer>,
    /// What a component must send (Bearer) to validate a session.
    pub check_token: Arc<SharedToken>,
    /// `BEHIND_PROXY=true`: only a proxy reaches Identity, so the browser's address is
    /// the last `X-Forwarded-For` entry.
    pub behind_proxy: bool,
    /// Where sign-in may send a browser back to: paths starting with one of these.
    pub return_prefixes: Arc<Vec<String>>,
    /// Seals each authenticator secret to its user, so a copy of the database alone
    /// can't make codes.
    pub totp_key: Arc<mfa::SealKey>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    server::init_tracing();
    let command = env::args().nth(1);

    if command.as_deref() == Some("keygen") {
        return keygen();
    }

    let database_url =
        env::var("DATABASE_URL").map_err(|_| anyhow::anyhow!("DATABASE_URL must be set"))?;
    if !database_url
        .to_ascii_lowercase()
        .contains("sslmode=verify-full")
    {
        tracing::warn!(
            "DATABASE_URL doesn't set sslmode=verify-full: the database's certificate isn't checked"
        );
    }
    let options = PgConnectOptions::from_str(&database_url)?;

    match command.as_deref() {
        Some("migrate") => {
            let password = env::var("IDENTITY_DB_PASSWORD").map_err(|_| {
                anyhow::anyhow!("IDENTITY_DB_PASSWORD must be set: the identity role's password")
            })?;
            return database::migrate(options, password.trim()).await;
        }
        Some("add-admin") => {
            let name = env::args()
                .nth(2)
                .ok_or_else(|| anyhow::anyhow!("usage: identity add-admin <name>"))?;
            let db = PgPoolOptions::new()
                .max_connections(1)
                .connect_with(options)
                .await?;
            return add_admin(&db, &name).await;
        }
        Some("setup-code") => {
            let name = env::args()
                .nth(2)
                .ok_or_else(|| anyhow::anyhow!("usage: identity setup-code <name>"))?;
            let db = PgPoolOptions::new()
                .max_connections(1)
                .connect_with(options)
                .await?;
            return setup_code(&db, &name).await;
        }
        Some("test-account") => {
            let name = env::args()
                .nth(2)
                .ok_or_else(|| anyhow::anyhow!("usage: identity test-account <name>"))?;
            let db = PgPoolOptions::new()
                .max_connections(1)
                .connect_with(options)
                .await?;
            return test_account(&db, &name).await;
        }
        Some(other) => anyhow::bail!(
            "unknown command {other}: keygen, migrate, add-admin, setup-code or test-account"
        ),
        None => {}
    }

    let signer = Signer::from_base64(&env::var("IDENTITY_SIGNING_KEY").map_err(|_| {
        anyhow::anyhow!("IDENTITY_SIGNING_KEY must be set (generate keys with `identity keygen`)")
    })?)?;
    // With SESSION_CHECK_TOKEN_OLD too, while the components move to a new one.
    let check_token = SharedToken::from_env("SESSION_CHECK_TOKEN")?;
    if check_token.retired() > 0 {
        tracing::info!("token change: SESSION_CHECK_TOKEN_OLD is accepted too, until it's removed");
    }
    let totp_key = mfa::SealKey::from_base64(&Zeroizing::new(
        env::var("IDENTITY_TOTP_KEY").map_err(|_| {
            anyhow::anyhow!("IDENTITY_TOTP_KEY must be set (generate keys with `identity keygen`)")
        })?,
    ))?;
    if mfa::reuse_allowed() {
        tracing::warn!(
            "IDENTITY_TOTP_ALLOW_REUSE: an authenticator code may be used more than once (a test build only)"
        );
    }
    let return_prefixes = env::var("RETURN_PREFIXES")
        .unwrap_or_else(|_| "/".into())
        .split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| p.starts_with('/'))
        .collect::<Vec<_>>();

    // Lazy: connections open on first use, so Identity starts (and says the database is
    // down) even while Postgres is unavailable.
    let db = PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(3))
        .connect_lazy_with(options);
    database::check_runtime(&db).await?;
    sessions::spawn_sweeper(db.clone());

    let state = AppState {
        db,
        signer: Arc::new(signer),
        check_token: Arc::new(check_token),
        behind_proxy: env::var("BEHIND_PROXY").is_ok_and(|v| v == "true"),
        return_prefixes: Arc::new(return_prefixes),
        totp_key: Arc::new(totp_key),
    };
    tracing::info!(
        "Identity starting; its public key is {}",
        state.signer.public_key_base64()
    );

    let router = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/health/db", get(health_db))
        .merge(internal::routes())
        .merge(web::routes(state.clone()))
        .with_state(state);
    server::serve(
        server::security_headers(router),
        server::port_from_env(3000),
    )
    .await
}

async fn health_db(State(s): State<AppState>) -> StatusCode {
    match sqlx::query("SELECT 1").execute(&s.db).await {
        Ok(_) => StatusCode::OK,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

/// 32 random bytes, base64url: safe in URLs and Postgres connection strings.
fn random_secret() -> String {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes).expect("the operating system's random numbers");
    URL_SAFE_NO_PAD.encode(*bytes)
}

fn keygen() -> anyhow::Result<()> {
    let (signing, public) = identity_token::generate_keys()?;
    println!("# Identity's keys. IDENTITY_SIGNING_KEY stays with Identity alone;");
    println!("# IDENTITY_PUBLIC_KEY goes to whoever checks identity tokens (the Broker);");
    println!("# SESSION_CHECK_TOKEN to Identity and every component that checks sessions.");
    println!("IDENTITY_SIGNING_KEY={}", *signing);
    println!("IDENTITY_PUBLIC_KEY={public}");
    println!("SESSION_CHECK_TOKEN={}", random_secret());
    println!("IDENTITY_DB_PASSWORD={}", random_secret());
    println!("IDENTITY_TOTP_KEY={}", random_secret());
    Ok(())
}

/// Create the admin `name`, with a password typed twice on the terminal (hidden), or one
/// line from stdin when it isn't a terminal.
async fn add_admin(db: &PgPool, name: &str) -> anyhow::Result<()> {
    if !valid_name(name) {
        anyhow::bail!("a name is 1-64 letters, digits, '.', '_', '-' or '@'");
    }
    let password = if std::io::stdin().is_terminal() {
        let first = rpassword::prompt_password(format!("Password for {name}: "))?;
        let again = rpassword::prompt_password("The same again: ")?;
        if first != again {
            anyhow::bail!("the two passwords don't match");
        }
        first
    } else {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        line.trim_end_matches(['\r', '\n']).to_string()
    };
    user_rules::check_new_password(name, &password).map_err(|e| anyhow::anyhow!(e))?;
    let hash = tokio::task::spawn_blocking(move || user_rules::hash_password(&password)).await??;
    let mut tx = db.begin().await?;
    let user_id = users::insert(&mut tx, name, &hash, Role::Admin)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    audit::record(
        &mut tx,
        name,
        "user.create",
        &format!("user {name}"),
        "role admin, by identity add-admin",
    )
    .await?;
    let (code, until) = mfa::issue_setup_code(&mut tx, user_id).await?;
    tx.commit().await?;
    eprintln!(
        "{name} is an admin. At /identity/sign-in, after the password, enter this setup code \
         to set up an authenticator app (it works once, until {until}):"
    );
    println!("{}", *code);
    Ok(())
}

/// Add the test account `name`: role user, a random 32-character password (printed, alone,
/// on stdout), and no authenticator code at sign-in. A name already taken is refused, so
/// no real user becomes one.
async fn test_account(db: &PgPool, name: &str) -> anyhow::Result<()> {
    if !valid_name(name) {
        anyhow::bail!("a name is 1-64 letters, digits, '.', '_', '-' or '@'");
    }
    // 24 random bytes: guessing it isn't a way in, whatever the sign-in limits.
    let password = random_password()?;
    user_rules::check_new_password(name, &password).map_err(|e| anyhow::anyhow!(e))?;
    let to_hash = password.to_string();
    let hash = tokio::task::spawn_blocking(move || user_rules::hash_password(&to_hash)).await??;
    let mut tx = db.begin().await?;
    users::insert_test_account(&mut tx, name, &hash)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    audit::record(
        &mut tx,
        name,
        "user.create",
        &format!("user {name}"),
        "role user, a test account: signs in without a code, by identity test-account",
    )
    .await?;
    tx.commit().await?;
    eprintln!(
        "{name} is a test account: it signs in with this password alone, no code. \
         Keep it safe; disable it on the Users page when testing is done."
    );
    println!("{}", *password);
    Ok(())
}

/// 24 random bytes from the operating system, as base64url: 32 characters.
fn random_password() -> anyhow::Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0u8; 24]);
    getrandom::fill(&mut *bytes)
        .map_err(|e| anyhow::anyhow!("no random numbers from the operating system: {e}"))?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(*bytes)))
}

/// Reset `name`'s authenticator app, end their sessions, and print a new setup code.
async fn setup_code(db: &PgPool, name: &str) -> anyhow::Result<()> {
    if !valid_name(name) {
        anyhow::bail!("a name is 1-64 letters, digits, '.', '_', '-' or '@'");
    }
    let mut tx = db.begin().await?;
    let user_id = users::id_of(&mut tx, name)
        .await?
        .ok_or_else(|| anyhow::anyhow!("there's no user {name}"))?;
    let (code, until) = mfa::issue_setup_code(&mut tx, user_id).await?;
    let ended = sessions::end_all(&mut tx, user_id, None).await?;
    audit::record(
        &mut tx,
        name,
        "user.mfa",
        &format!("user {name}"),
        &format!(
            "authenticator reset, new setup code, {ended} sessions ended, by identity setup-code"
        ),
    )
    .await?;
    tx.commit().await?;
    eprintln!("{name}'s authenticator is reset. Their setup code (works once, until {until}):");
    println!("{}", *code);
    Ok(())
}
