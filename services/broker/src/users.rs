//! Sign-ins and user management, against the `users` table.
//!
//! - `POST /auth/sign-in` (any caller): is this name and password right? Answers who they
//!   are (name, role), or `null`. Disabled users and unknown names get `null` too, after
//!   the same argon2 check, so the time taken doesn't tell them apart. Too many attempts
//!   get 429 without a check (see [`common::throttle`]): per name and per browser address,
//!   which the web app passes on.
//! - `POST /auth/password` (any caller): the signed-in person changes their own password,
//!   giving the current one.
//! - `/users…` (the Users app's `ADMIN_TOKEN`, and only for an active admin): list, add,
//!   change the role of, disable or re-enable, and set the password of users. An admin
//!   can't disable or demote themselves, so there is always one admin left.
//!
//! Every change is in the audit log. Hashing is slow on purpose (about 19 MiB and a few
//! tens of milliseconds each), so at most two run at once, and a request that can't get
//! a turn within [`HASH_WAIT`] gets 503 rather than waiting on: a queue of them would
//! otherwise make everyone's sign-in time out.

use std::{
    io::IsTerminal,
    net::IpAddr,
    sync::{LazyLock, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    Extension, Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    middleware,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use common::throttle::Throttle;
use common::users::{
    self, MAX_PASSWORD_LEN, NewUser, PasswordChange, PasswordReset, Role, SignInRequest, SignedIn,
    User, UserChange, valid_name,
};
use sqlx::{PgConnection, PgPool};
use tokio::sync::Semaphore;

use crate::{
    AppState, audit,
    auth::{self, Actor},
    error::AppError,
};

pub fn routes(state: AppState) -> Router<AppState> {
    let auth = Router::new()
        .route("/auth/sign-in", post(sign_in))
        .route("/auth/password", post(change_own_password))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::any_caller,
        ));
    let admin = Router::new()
        .route("/users", get(list).post(create))
        .route("/users/{id}", post(change))
        .route("/users/{id}/password", post(reset_password))
        .route_layer(middleware::from_fn_with_state(state, auth::admin_only));
    auth.merge(admin)
}

// ---- Hashing ----

static HASHING: Semaphore = Semaphore::const_new(2);

/// The longest a request waits for a turn to hash: under the web apps' 3-second limit
/// for a Broker call, so they get a clear answer.
pub const HASH_WAIT: Duration = Duration::from_secs(2);

static THROTTLE: LazyLock<Throttle> = LazyLock::new(Throttle::default);

/// A turn at hashing, or 503 if there isn't one within [`HASH_WAIT`].
async fn hashing_turn() -> Result<tokio::sync::SemaphorePermit<'static>, AppError> {
    match tokio::time::timeout(HASH_WAIT, HASHING.acquire()).await {
        Ok(Ok(permit)) => Ok(permit),
        Ok(Err(e)) => Err(AppError::Internal(e.to_string())),
        Err(_) => {
            tracing::warn!("password checks are all busy: refused one");
            Err(AppError::Busy(
                "too many sign-ins at once: try again in a moment".into(),
            ))
        }
    }
}

/// Hash a new password (off the async threads, two at a time).
async fn hash(password: String) -> Result<String, AppError> {
    let _permit = hashing_turn().await?;
    tokio::task::spawn_blocking(move || users::hash_password(&password))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(|e| AppError::Internal(e.to_string()))
}

/// Check `password` against `hash`, or against a made-up hash when there's none (an
/// unknown name), so both take as long.
async fn verify(hash: Option<String>, password: String) -> Result<bool, AppError> {
    static DUMMY: OnceLock<String> = OnceLock::new();
    let known = hash.is_some();
    let hash = match hash {
        Some(h) => h,
        None => DUMMY
            .get_or_init(|| {
                users::hash_password("not anyone's password at all").unwrap_or_default()
            })
            .clone(),
    };
    let _permit = hashing_turn().await?;
    let ok = tokio::task::spawn_blocking(move || users::verify_password(&hash, &password))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(ok && known)
}

// ---- Rows ----

const COLUMNS: &str = "id, name, role, active, created_at, updated_at, password_changed_at";

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    name: String,
    role: String,
    active: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    password_changed_at: DateTime<Utc>,
}

impl Row {
    fn into_user(self) -> Result<User, AppError> {
        Ok(User {
            id: self.id,
            role: Role::parse(&self.role)
                .ok_or_else(|| AppError::Internal(format!("unknown role {}", self.role)))?,
            name: self.name,
            active: self.active,
            created_at: self.created_at,
            updated_at: self.updated_at,
            password_changed_at: self.password_changed_at,
        })
    }
}

fn body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, AppError> {
    // Not `e.body_text()`: it could quote a password.
    payload
        .map(|Json(v)| v)
        .map_err(|_| AppError::BadRequest("the request body isn't what this endpoint takes".into()))
}

// ---- Sign-in and your own password ----

async fn sign_in(
    State(s): State<AppState>,
    payload: Result<Json<SignInRequest>, JsonRejection>,
) -> Result<Json<Option<SignedIn>>, AppError> {
    let req = body(payload)?;
    if !valid_name(&req.name) || req.password.chars().count() > MAX_PASSWORD_LEN {
        return Ok(Json(None));
    }
    // An address that isn't one (or none) shares one allowance with all the others.
    let client = req
        .client
        .as_deref()
        .and_then(|c| c.parse::<IpAddr>().ok())
        .map_or_else(|| "unknown".to_string(), |ip| ip.to_string());
    let attempt = match THROTTLE.start(&req.name, &client, Instant::now()) {
        Ok(attempt) => attempt,
        Err(wait) => {
            tracing::warn!(user = %req.name, client, "sign-in refused: too many attempts");
            return Err(AppError::TooManyRequests(format!(
                "too many sign-in attempts: try again in {} seconds",
                wait.as_secs().max(1)
            )));
        }
    };
    let row: Option<(String, String, bool)> =
        sqlx::query_as("SELECT password_hash, role, active FROM users WHERE name = $1")
            .bind(&req.name)
            .fetch_optional(&s.db)
            .await?;
    let (hash, role, active) = match row {
        Some((h, r, a)) => (Some(h), Role::parse(&r), a),
        None => (None, None, false),
    };
    let right = verify(hash, req.password).await?;
    match role {
        Some(role) if right && active => {
            THROTTLE.succeeded(attempt);
            Ok(Json(Some(SignedIn {
                name: req.name,
                role,
            })))
        }
        _ => {
            tracing::warn!(user = %req.name, client, "sign-in refused");
            Ok(Json(None))
        }
    }
}

async fn change_own_password(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<PasswordChange>, JsonRejection>,
) -> Result<Json<User>, AppError> {
    let name = actor.user()?.to_string();
    let req = body(payload)?;
    users::check_new_password(&name, &req.new_password).map_err(AppError::BadRequest)?;
    let hash_now: Option<String> =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE name = $1 AND active")
            .bind(&name)
            .fetch_optional(&s.db)
            .await?;
    if !verify(hash_now, req.current_password).await? {
        return Err(AppError::BadRequest(
            "the current password isn't right".into(),
        ));
    }
    let new_hash = hash(req.new_password).await?;
    let mut tx = s.db.begin().await?;
    let user = set_password(&mut tx, "name = $2", &name, &new_hash).await?;
    audit::record(
        &mut tx,
        &actor,
        "user.password",
        &format!("user {name}"),
        "changed their own password",
    )
    .await?;
    tx.commit().await?;
    Ok(Json(user))
}

/// Set the password of the user `WHERE <filter>` ($2 is `key`).
async fn set_password(
    conn: &mut PgConnection,
    filter: &str,
    key: &str,
    hash: &str,
) -> Result<User, AppError> {
    sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "UPDATE users SET password_hash = $1, password_changed_at = now(), updated_at = now()
         WHERE {filter}
         RETURNING {COLUMNS}"
    )))
    .bind(hash)
    .bind(key)
    .fetch_optional(conn)
    .await?
    .ok_or(AppError::NotFound)?
    .into_user()
}

// ---- Admins: /users ----

/// 403 unless the person behind the request is an active admin.
async fn require_admin(conn: &mut PgConnection, actor: &Actor) -> Result<String, AppError> {
    let name = actor.user()?;
    let admin: Option<bool> =
        sqlx::query_scalar("SELECT role = 'admin' AND active FROM users WHERE name = $1")
            .bind(name)
            .fetch_optional(conn)
            .await?;
    if admin != Some(true) {
        tracing::warn!(user = name, "refused: not an active admin");
        return Err(AppError::Forbidden("only admins may manage users".into()));
    }
    Ok(name.to_string())
}

async fn list(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Vec<User>>, AppError> {
    let mut conn = s.db.acquire().await?;
    require_admin(&mut conn, &actor).await?;
    let rows = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM users ORDER BY name"
    )))
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter()
        .map(Row::into_user)
        .collect::<Result<_, _>>()
        .map(Json)
}

async fn create(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<NewUser>, JsonRejection>,
) -> Result<(StatusCode, Json<User>), AppError> {
    let req = body(payload)?;
    if !valid_name(&req.name) {
        return Err(AppError::BadRequest(
            "a name is 1-64 letters, digits, '.', '_', '-' or '@'".into(),
        ));
    }
    users::check_new_password(&req.name, &req.password).map_err(AppError::BadRequest)?;
    {
        let mut conn = s.db.acquire().await?;
        require_admin(&mut conn, &actor).await?;
    }
    let password_hash = hash(req.password).await?;
    let mut tx = s.db.begin().await?;
    require_admin(&mut tx, &actor).await?;
    let user = insert(&mut tx, &req.name, &password_hash, req.role).await?;
    audit::record(
        &mut tx,
        &actor,
        "user.create",
        &format!("user {}", user.name),
        &format!("role {}", user.role),
    )
    .await?;
    tx.commit().await?;
    tracing::info!(user = %user.name, role = %user.role, "user created");
    Ok((StatusCode::CREATED, Json(user)))
}

async fn insert(
    conn: &mut PgConnection,
    name: &str,
    password_hash: &str,
    role: Role,
) -> Result<User, AppError> {
    let row = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "INSERT INTO users (name, password_hash, role) VALUES ($1, $2, $3) RETURNING {COLUMNS}"
    )))
    .bind(name)
    .bind(password_hash)
    .bind(role.as_str())
    .fetch_one(conn)
    .await;
    match row {
        Ok(row) => row.into_user(),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Err(AppError::Conflict(
            format!("there's already a user called {name}"),
        )),
        Err(e) => Err(e.into()),
    }
}

async fn change(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<UserChange>, JsonRejection>,
) -> Result<Json<User>, AppError> {
    let req = body(payload)?;
    if req.role.is_none() && req.active.is_none() {
        return Err(AppError::BadRequest(
            "nothing to change: give role or active".into(),
        ));
    }
    let mut tx = s.db.begin().await?;
    let me = require_admin(&mut tx, &actor).await?;
    let current = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM users WHERE id = $1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?
    .into_user()?;
    // So there's always an admin left to fix things.
    if current.name == me && (req.active == Some(false) || req.role == Some(Role::User)) {
        return Err(AppError::Conflict(
            "you can't disable yourself or take away your own admin role".into(),
        ));
    }
    let row = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "UPDATE users SET role = COALESCE($2, role), active = COALESCE($3, active),
             updated_at = now()
         WHERE id = $1
         RETURNING {COLUMNS}"
    )))
    .bind(id)
    .bind(req.role.map(Role::as_str))
    .bind(req.active)
    .fetch_one(&mut *tx)
    .await?;
    let user = row.into_user()?;
    let mut what = Vec::new();
    if user.role != current.role {
        what.push(format!("role {} → {}", current.role, user.role));
    }
    if user.active != current.active {
        what.push(if user.active { "enabled" } else { "disabled" }.to_string());
    }
    if what.is_empty() {
        what.push("no change".into());
    }
    audit::record(
        &mut tx,
        &actor,
        "user.change",
        &format!("user {}", user.name),
        &what.join(", "),
    )
    .await?;
    tx.commit().await?;
    tracing::info!(user = %user.name, change = %what.join(", "), "user changed");
    Ok(Json(user))
}

async fn reset_password(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<PasswordReset>, JsonRejection>,
) -> Result<Json<User>, AppError> {
    let req = body(payload)?;
    {
        let mut conn = s.db.acquire().await?;
        require_admin(&mut conn, &actor).await?;
        let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::NotFound)?;
        users::check_new_password(&name, &req.password).map_err(AppError::BadRequest)?;
    }
    let new_hash = hash(req.password).await?;
    let mut tx = s.db.begin().await?;
    require_admin(&mut tx, &actor).await?;
    let user = set_password(&mut tx, "id = $2::bigint", &id.to_string(), &new_hash).await?;
    audit::record(
        &mut tx,
        &actor,
        "user.password",
        &format!("user {}", user.name),
        "set by an admin",
    )
    .await?;
    tx.commit().await?;
    tracing::info!(user = %user.name, "password set by an admin");
    Ok(Json(user))
}

// ---- broker add-admin ----

/// Create the admin `name` with a password typed twice on the terminal (hidden), or one
/// line from stdin when it isn't a terminal. Logged as created by `setup`.
pub async fn add_admin(db: &PgPool, name: &str) -> anyhow::Result<()> {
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
    users::check_new_password(name, &password).map_err(|e| anyhow::anyhow!(e))?;
    let password_hash =
        tokio::task::spawn_blocking(move || users::hash_password(&password)).await??;
    let mut tx = db.begin().await?;
    let user = insert(&mut tx, name, &password_hash, Role::Admin)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    audit::record(
        &mut tx,
        &Actor::setup(name),
        "user.create",
        &format!("user {name}"),
        "role admin, by broker add-admin",
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    tx.commit().await?;
    eprintln!(
        "{} is an admin: sign in to the Users app to add everyone else.",
        user.name
    );
    Ok(())
}
