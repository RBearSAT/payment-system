//! Identity's own database, on the same Postgres server as the Broker's but separate from
//! it: neither service's role can connect to the other's database.
//!
//! - `identity migrate` connects as the server's **admin** (a superuser) with the
//!   Broker's database in its `DATABASE_URL`. It creates the `identity` database if it's
//!   missing, applies the migrations, sets up the `identity` role with exactly the rights
//!   below, and copies the users across from the Broker's `users` table (see
//!   [`copy_users`]). Safe to run again.
//! - Identity itself connects as **`identity`**: it may read, add and change rows, delete
//!   sessions, waiting sign-ins and sign-in limits, replace recovery codes, and only add
//!   to the audit log. Nothing else: no schema changes, no other databases or roles, no
//!   superuser powers.

use sqlx::{
    AssertSqlSafe, PgPool,
    migrate::Migrator,
    postgres::{PgConnectOptions, PgPoolOptions},
};

/// The migrations in ./migrations, embedded at compile time.
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The role Identity runs as, and the name of its database.
pub const RUNTIME_ROLE: &str = "identity";
pub const DATABASE: &str = "identity";

/// Create the database (if need be), migrate it, set up the role and copy the users.
/// `admin` points at the Broker's database, as the server's admin.
pub async fn migrate(admin: PgConnectOptions, password: &str) -> anyhow::Result<()> {
    check_password(password)?;
    let source = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(admin.clone())
        .await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(DATABASE)
            .fetch_one(&source)
            .await?;
    if !exists {
        // CREATE DATABASE can't run in a transaction or take parameters; the name is ours.
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {DATABASE}")))
            .execute(&source)
            .await?;
        tracing::info!("database {DATABASE} created");
    }

    let db = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(admin.database(DATABASE))
        .await?;
    MIGRATOR.run(&db).await?;
    tracing::info!("identity migrations applied");
    set_up_role(&db, password).await?;
    copy_users(&source, &db).await?;
    Ok(())
}

async fn set_up_role(db: &PgPool, password: &str) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
            .bind(RUNTIME_ROLE)
            .fetch_one(&mut *tx)
            .await?;
    let role = RUNTIME_ROLE;
    let verb = if exists { "ALTER" } else { "CREATE" };
    let statements: [(&str, &[&str]); 12] = [
        (
            "%s ROLE %I WITH LOGIN PASSWORD %L NOSUPERUSER NOCREATEDB NOCREATEROLE \
             NOREPLICATION NOBYPASSRLS NOINHERIT CONNECTION LIMIT 20",
            &[verb, role, password],
        ),
        // Only Identity may connect to this database (the admin always can).
        ("REVOKE ALL ON DATABASE %I FROM PUBLIC", &[DATABASE]),
        ("GRANT CONNECT ON DATABASE %I TO %I", &[DATABASE, role]),
        ("REVOKE CREATE ON SCHEMA public FROM PUBLIC", &[]),
        ("GRANT USAGE ON SCHEMA public TO %I", &[role]),
        // Start from nothing each time, so a right removed here is removed from the role.
        ("REVOKE ALL ON ALL TABLES IN SCHEMA public FROM %I", &[role]),
        (
            "REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM %I",
            &[role],
        ),
        (
            "GRANT SELECT, INSERT, UPDATE ON ALL TABLES IN SCHEMA public TO %I",
            &[role],
        ),
        // The sweep removes expired and stale sessions and sign-ins; a sign-in waiting
        // for its code is deleted when it's used, and old recovery codes when new ones
        // are made. A sign-in that goes through deletes that name's strikes, and old
        // strikes are deleted once there are many. Nothing else is ever deleted.
        (
            "GRANT DELETE ON sessions, pending_sign_ins, recovery_codes, \
             sign_in_name_strikes, sign_in_client_strikes TO %I",
            &[role],
        ),
        ("REVOKE INSERT, UPDATE ON _sqlx_migrations FROM %I", &[role]),
        ("REVOKE UPDATE ON audit_log FROM %I", &[role]),
        (
            "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO %I",
            &[role],
        ),
    ];
    for (template, args) in statements {
        // These statements can't take bound parameters, so Postgres fills in the
        // template itself, quoting each name (%I) and value (%L).
        let sql: String = sqlx::query_scalar("SELECT format($1, VARIADIC $2::text[])")
            .bind(template)
            .bind(args)
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query(AssertSqlSafe(sql)).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    tracing::info!(
        "role {RUNTIME_ROLE} {}: it may read, add and change rows, and delete sessions, \
         sign-ins, recovery codes and sign-in limits",
        if exists { "updated" } else { "created" }
    );
    Ok(())
}

/// One user, as both databases store them.
#[derive(sqlx::FromRow)]
struct CopiedUser {
    name: String,
    password_hash: String,
    role: String,
    active: bool,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
    password_changed_at: chrono::DateTime<chrono::Utc>,
}

/// Copy users from the Broker's `users` table (`retired_users` since the Broker stopped
/// keeping users): a user who's new there is added, and one changed there since (role,
/// status, password) is updated. A user changed more recently here keeps Identity's
/// version. The hashes are copied as they are, so every password keeps working. Nothing
/// to copy once an admin has dropped the table.
async fn copy_users(source: &PgPool, db: &PgPool) -> anyhow::Result<()> {
    let table: Option<String> = sqlx::query_scalar(
        "SELECT t FROM (VALUES (1, 'users'), (2, 'retired_users')) AS c(n, t)
         WHERE to_regclass('public.' || t) IS NOT NULL ORDER BY n LIMIT 1",
    )
    .fetch_one(source)
    .await?;
    // Fixed queries, one per table name: nothing from the database is spliced into SQL.
    let query = match table.as_deref() {
        Some("users") => {
            "SELECT name, password_hash, role, active, created_at, updated_at, password_changed_at
             FROM users ORDER BY id"
        }
        Some("retired_users") => {
            "SELECT name, password_hash, role, active, created_at, updated_at, password_changed_at
             FROM retired_users ORDER BY id"
        }
        _ => {
            tracing::info!("no users table in the Broker's database: nothing to copy");
            return Ok(());
        }
    };
    let users = sqlx::query_as::<_, CopiedUser>(query)
        .fetch_all(source)
        .await?;
    let mut tx = db.begin().await?;
    let mut copied = 0u64;
    for u in &users {
        copied += sqlx::query(
            "INSERT INTO users
                 (name, password_hash, role, active, created_at, updated_at, password_changed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (name) DO UPDATE SET
                 password_hash = EXCLUDED.password_hash, role = EXCLUDED.role,
                 active = EXCLUDED.active, updated_at = EXCLUDED.updated_at,
                 password_changed_at = EXCLUDED.password_changed_at
             WHERE users.updated_at < EXCLUDED.updated_at",
        )
        .bind(&u.name)
        .bind(&u.password_hash)
        .bind(&u.role)
        .bind(u.active)
        .bind(u.created_at)
        .bind(u.updated_at)
        .bind(u.password_changed_at)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    tx.commit().await?;
    tracing::info!(
        "users copied from the Broker's database: {copied} added or updated, {} already current",
        users.len() as u64 - copied
    );
    Ok(())
}

/// The password goes into a connection URL: keep it to characters needing no escaping.
fn check_password(password: &str) -> anyhow::Result<()> {
    let ok_chars = password
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if password.len() < 24 || !ok_chars {
        anyhow::bail!(
            "IDENTITY_DB_PASSWORD must be at least 24 letters, digits, - or _ \
             (generate one with `identity keygen`)"
        );
    }
    Ok(())
}

/// Before serving: refuse to run with admin rights, or against a database that
/// `identity migrate` hasn't brought up to date.
pub async fn check_runtime(db: &PgPool) -> anyhow::Result<()> {
    let (user, superuser, createrole): (String, bool, bool) = sqlx::query_as(
        "SELECT rolname::text, rolsuper, rolcreaterole FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(db)
    .await?;
    if superuser || createrole {
        anyhow::bail!(
            "Identity is connected to Postgres as {user}, which can administer the database. \
             Run `identity migrate` with the admin's DATABASE_URL, then start Identity as the \
             {RUNTIME_ROLE} role (IDENTITY_DB_PASSWORD)"
        );
    }
    let applied: Option<i64> =
        sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success")
            .fetch_one(db)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "can't read the migration history ({e}): run `identity migrate` first"
                )
            })?;
    let expected = MIGRATOR.iter().map(|m| m.version).max();
    if applied < expected {
        anyhow::bail!("Identity's database is missing migrations: run `identity migrate` first");
    }
    tracing::info!("connected as {user}: no admin rights, migrations up to date");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords() {
        assert!(check_password(&"a1".repeat(24)).is_ok());
        assert!(check_password("short").is_err());
        assert!(check_password(&format!("{}/x", "a".repeat(30))).is_err());
    }
}
