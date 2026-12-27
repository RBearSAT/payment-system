//! Users, for admins: list, add, change the role of, disable or re-enable, and set the
//! password of anyone. Nobody is deleted. An admin can't disable or demote themselves, so
//! there's always an admin left. Every change is in the audit log, and disabling someone
//! or setting their password ends their sessions at once.

use chrono::{DateTime, Utc};
use common::users::{self as rules, Role, valid_name};
use sqlx::{PgConnection, PgPool};

use zeroize::Zeroizing;

use crate::{audit, mfa, passwords, sessions};

/// Why a change didn't happen, in words fit to show the admin.
#[derive(Debug)]
pub enum Refused {
    Invalid(String),
    Conflict(String),
    /// The current password given with a change isn't right (a guess, as far as the
    /// sign-in throttle is concerned).
    WrongPassword,
    NotAdmin,
    NotFound,
    Busy(passwords::Busy),
    Database(sqlx::Error),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(m) | Self::Conflict(m) => f.write_str(m),
            Self::WrongPassword => f.write_str("the current password isn't right"),
            Self::NotAdmin => f.write_str("only admins may manage users"),
            Self::NotFound => f.write_str("no such user"),
            Self::Busy(passwords::Busy::TooMany) => f.write_str("too many password checks at once"),
            Self::Busy(passwords::Busy::Failed(e)) => write!(f, "password hashing failed: {e}"),
            Self::Database(e) => write!(f, "database: {e}"),
        }
    }
}

impl From<sqlx::Error> for Refused {
    fn from(e: sqlx::Error) -> Self {
        Self::Database(e)
    }
}

impl From<passwords::Busy> for Refused {
    fn from(e: passwords::Busy) -> Self {
        Self::Busy(e)
    }
}

pub struct User {
    pub id: i64,
    pub name: String,
    pub role: Role,
    pub active: bool,
    pub created_at: DateTime<Utc>,
    pub password_changed_at: DateTime<Utc>,
    /// When they last set up their authenticator app, if it's set up.
    pub totp_since: Option<DateTime<Utc>>,
    /// When their setup code stops working, if they have one.
    pub setup_code_expires: Option<DateTime<Utc>>,
    /// Signs in with a password alone, for testing (never an admin).
    pub test_account: bool,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    name: String,
    role: String,
    active: bool,
    created_at: DateTime<Utc>,
    password_changed_at: DateTime<Utc>,
    totp_since: Option<DateTime<Utc>>,
    setup_code_expires: Option<DateTime<Utc>>,
    test_account: bool,
}

const COLUMNS: &str = "id, name, role, active, created_at, password_changed_at, totp_since, \
                       setup_code_expires, test_account";

impl Row {
    fn into_user(self) -> Result<User, Refused> {
        Ok(User {
            role: Role::parse(&self.role).ok_or(Refused::NotFound)?,
            id: self.id,
            name: self.name,
            active: self.active,
            created_at: self.created_at,
            password_changed_at: self.password_changed_at,
            totp_since: self.totp_since,
            setup_code_expires: self.setup_code_expires,
            test_account: self.test_account,
        })
    }
}

/// Refused unless `me` is still an active admin (checked in the change's transaction).
async fn require_admin(conn: &mut PgConnection, me: &str) -> Result<(), Refused> {
    let admin: Option<bool> =
        sqlx::query_scalar("SELECT role = 'admin' AND active FROM users WHERE name = $1")
            .bind(me)
            .fetch_optional(conn)
            .await?;
    if admin != Some(true) {
        tracing::warn!(user = me, "refused: not an active admin");
        return Err(Refused::NotAdmin);
    }
    Ok(())
}

pub async fn list(db: &PgPool) -> Result<Vec<User>, Refused> {
    sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM users ORDER BY name"
    )))
    .fetch_all(db)
    .await?
    .into_iter()
    .map(Row::into_user)
    .collect()
}

pub async fn insert(
    conn: &mut PgConnection,
    name: &str,
    password_hash: &str,
    role: Role,
) -> Result<i64, Refused> {
    let id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO users (name, password_hash, role) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(name)
    .bind(password_hash)
    .bind(role.as_str())
    .fetch_one(conn)
    .await;
    match id {
        Ok(id) => Ok(id),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Err(Refused::Conflict(
            format!("there's already a user called {name}"),
        )),
        Err(e) => Err(e.into()),
    }
}

/// A setup code as it's shown, and when it stops working.
pub type SetupCode = (Zeroizing<String>, String);

/// Add a user; returns their setup code, for their authenticator app.
pub async fn create(
    db: &PgPool,
    me: &str,
    name: &str,
    role: Role,
    password: String,
) -> Result<SetupCode, Refused> {
    if !valid_name(name) {
        return Err(Refused::Invalid(
            "a name is 1-64 letters, digits, '.', '_', '-' or '@'".into(),
        ));
    }
    rules::check_new_password(name, &password).map_err(Refused::Invalid)?;
    let hash = passwords::hash(password).await?;
    let mut tx = db.begin().await?;
    require_admin(&mut tx, me).await?;
    let id = insert(&mut tx, name, &hash, role).await?;
    let code = mfa::issue_setup_code(&mut tx, id).await?;
    audit::record(
        &mut tx,
        me,
        "user.create",
        &format!("user {name}"),
        &format!("role {role}, setup code issued"),
    )
    .await?;
    tx.commit().await?;
    tracing::info!(user = name, %role, "user created");
    Ok(code)
}

/// Reset user `id`'s authenticator app and issue them a new setup code: their old
/// secret and recovery codes stop working and their sessions end. Not for `me`'s own
/// account, so a stolen admin session can't take over its own second factor. Returns
/// their name and the code.
pub async fn reset_authenticator(
    db: &PgPool,
    me: &str,
    id: i64,
) -> Result<(String, SetupCode), Refused> {
    let mut tx = db.begin().await?;
    require_admin(&mut tx, me).await?;
    let (name, test_account): (String, bool) =
        sqlx::query_as("SELECT name, test_account FROM users WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Refused::NotFound)?;
    if test_account {
        return Err(Refused::Invalid(format!(
            "{name} is a test account: it signs in without a code, so it has no authenticator to reset"
        )));
    }
    if name == me {
        return Err(Refused::Invalid(
            "you can't reset your own authenticator: ask another admin, or run `identity setup-code` on the server".into(),
        ));
    }
    let code = mfa::issue_setup_code(&mut tx, id).await?;
    let ended = sessions::end_all(&mut tx, id, None).await?;
    audit::record(
        &mut tx,
        me,
        "user.mfa",
        &format!("user {name}"),
        &format!("authenticator reset, new setup code, {ended} sessions ended"),
    )
    .await?;
    tx.commit().await?;
    tracing::info!(user = %name, by = me, "authenticator reset");
    Ok((name, code))
}

/// Add a test account (role user): it signs in with `password_hash`'s password alone, no
/// code. Only the `identity test-account` command makes one. Returns its id.
pub async fn insert_test_account(
    conn: &mut PgConnection,
    name: &str,
    password_hash: &str,
) -> Result<i64, Refused> {
    let id = insert(&mut *conn, name, password_hash, Role::User).await?;
    sqlx::query("UPDATE users SET test_account = true WHERE id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(id)
}

/// Whether user `id` is a test account (signs in without a code).
pub async fn is_test_account(db: &PgPool, id: i64) -> Result<bool, sqlx::Error> {
    Ok(
        sqlx::query_scalar::<_, bool>("SELECT test_account FROM users WHERE id = $1")
            .bind(id)
            .fetch_optional(db)
            .await?
            .unwrap_or(false),
    )
}

/// The id of the user called `name`, if any.
pub async fn id_of(conn: &mut PgConnection, name: &str) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(name)
        .fetch_optional(conn)
        .await
}

/// What an admin can change about someone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    MakeAdmin,
    MakeUser,
    Disable,
    Enable,
}

/// Apply `change` to user `id`; returns their name.
pub async fn change(db: &PgPool, me: &str, id: i64, change: Change) -> Result<String, Refused> {
    let mut tx = db.begin().await?;
    require_admin(&mut tx, me).await?;
    let current = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM users WHERE id = $1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Refused::NotFound)?
    .into_user()?;
    if current.name == me && matches!(change, Change::Disable | Change::MakeUser) {
        return Err(Refused::Conflict(
            "you can't disable yourself or take away your own admin role".into(),
        ));
    }
    if current.test_account && change == Change::MakeAdmin {
        return Err(Refused::Conflict(format!(
            "{} is a test account (it signs in without a code), so it can't be an admin",
            current.name
        )));
    }
    let (role, active) = match change {
        Change::MakeAdmin => (Role::Admin, current.active),
        Change::MakeUser => (Role::User, current.active),
        Change::Disable => (current.role, false),
        Change::Enable => (current.role, true),
    };
    sqlx::query("UPDATE users SET role = $2, active = $3, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(role.as_str())
        .bind(active)
        .execute(&mut *tx)
        .await?;
    let what = match change {
        _ if role == current.role && active == current.active => "no change".to_string(),
        Change::MakeAdmin | Change::MakeUser => format!("role {} → {role}", current.role),
        Change::Disable => "disabled".into(),
        Change::Enable => "enabled".into(),
    };
    if change == Change::Disable {
        let ended = sessions::end_all(&mut tx, id, None).await?;
        tracing::info!(user = %current.name, ended, "disabled: sessions ended");
    }
    audit::record(
        &mut tx,
        me,
        "user.change",
        &format!("user {}", current.name),
        &what,
    )
    .await?;
    tx.commit().await?;
    tracing::info!(user = %current.name, change = %what, "user changed");
    Ok(current.name)
}

/// An admin sets user `id`'s password; their sessions end. Returns their name.
pub async fn reset_password(
    db: &PgPool,
    me: &str,
    id: i64,
    password: String,
) -> Result<String, Refused> {
    let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Refused::NotFound)?;
    rules::check_new_password(&name, &password).map_err(Refused::Invalid)?;
    let hash = passwords::hash(password).await?;
    let mut tx = db.begin().await?;
    require_admin(&mut tx, me).await?;
    set_password(&mut tx, id, &hash).await?;
    sessions::end_all(&mut tx, id, None).await?;
    audit::record(
        &mut tx,
        me,
        "user.password",
        &format!("user {name}"),
        "set by an admin",
    )
    .await?;
    tx.commit().await?;
    tracing::info!(user = %name, "password set by an admin");
    Ok(name)
}

/// Someone changes their own password, giving the current one. All their sessions end;
/// the caller starts a fresh one for the browser that asked.
pub async fn change_own_password(
    db: &PgPool,
    user_id: i64,
    name: &str,
    current: String,
    new: String,
) -> Result<(), Refused> {
    rules::check_new_password(name, &new).map_err(Refused::Invalid)?;
    let hash_now: Option<String> =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1 AND active")
            .bind(user_id)
            .fetch_optional(db)
            .await?;
    if !passwords::verify(hash_now, current).await? {
        return Err(Refused::WrongPassword);
    }
    let hash = passwords::hash(new).await?;
    let mut tx = db.begin().await?;
    set_password(&mut tx, user_id, &hash).await?;
    sessions::end_all(&mut tx, user_id, None).await?;
    audit::record(
        &mut tx,
        name,
        "user.password",
        &format!("user {name}"),
        "changed their own password",
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn set_password(conn: &mut PgConnection, id: i64, hash: &str) -> Result<(), Refused> {
    let done = sqlx::query(
        "UPDATE users SET password_hash = $2, password_changed_at = now(), updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(hash)
    .execute(conn)
    .await?
    .rows_affected();
    if done == 1 {
        Ok(())
    } else {
        Err(Refused::NotFound)
    }
}

/// What sign-in needs to know about someone.
pub struct ForSignIn {
    pub id: i64,
    pub password_hash: String,
    /// Active, with a role we know.
    pub usable: bool,
    /// When `password_hash` was set: a sign-in begun with it is only good while this
    /// stays the same.
    pub password_changed_at: DateTime<Utc>,
}

/// For sign-in: the user called `name`, if any.
pub async fn for_sign_in(db: &PgPool, name: &str) -> Result<Option<ForSignIn>, sqlx::Error> {
    let row: Option<(i64, String, String, bool, DateTime<Utc>)> = sqlx::query_as(
        "SELECT id, password_hash, role, active, password_changed_at FROM users WHERE name = $1",
    )
    .bind(name)
    .fetch_optional(db)
    .await?;
    Ok(row.map(
        |(id, password_hash, role, active, password_changed_at)| ForSignIn {
            id,
            password_hash,
            usable: active && Role::parse(&role).is_some(),
            password_changed_at,
        },
    ))
}

/// Whether user `id` is active and their password is still the one set at `as_of`.
pub async fn password_still(
    db: &PgPool,
    id: i64,
    as_of: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM users
                        WHERE id = $1 AND active AND password_changed_at = $2)",
    )
    .bind(id)
    .bind(as_of)
    .fetch_one(db)
    .await
}
