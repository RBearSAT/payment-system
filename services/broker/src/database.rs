//! The Broker's two database roles.
//!
//! - `broker migrate` connects as the database's **admin** (`POSTGRES_USER`, a superuser):
//!   it applies the migrations, then makes sure the `broker` role exists with the password
//!   in `BROKER_DB_PASSWORD` and exactly the rights below. It runs once, before the Broker
//!   starts (a Kubernetes init container, a one-shot Compose service).
//! - The Broker itself connects as **`broker`**: it may read, add and change rows in its
//!   own tables and use their sequences, and nothing else. No deleting rows, no changing
//!   the schema, the migration history or the audit log (it may only add to that), no other roles or databases, and none of the
//!   superuser powers (reading server files, running programs with `COPY … PROGRAM`). It
//!   won't start as a superuser, or against a database that's missing migrations.

use sqlx::{AssertSqlSafe, PgPool, migrate::Migrator};

/// The migrations in ./migrations, embedded at compile time.
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The role the Broker runs as.
pub const RUNTIME_ROLE: &str = "broker";

/// Apply the migrations and set up the runtime role. Safe to run again: it then only
/// re-applies the rights (and the password, so changing `BROKER_DB_PASSWORD` rotates it).
pub async fn migrate(admin: &PgPool, password: &str) -> anyhow::Result<()> {
    check_password(password)?;
    MIGRATOR.run(admin).await?;
    tracing::info!("database migrations applied");

    let mut tx = admin.begin().await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
            .bind(RUNTIME_ROLE)
            .fetch_one(&mut *tx)
            .await?;
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&mut *tx)
        .await?;
    let role = RUNTIME_ROLE;
    let verb = if exists { "ALTER" } else { "CREATE" };
    let statements: [(&str, &[&str]); 28] = [
        (
            "%s ROLE %I WITH LOGIN PASSWORD %L NOSUPERUSER NOCREATEDB NOCREATEROLE \
             NOREPLICATION NOBYPASSRLS NOINHERIT CONNECTION LIMIT 20",
            &[verb, role, password],
        ),
        // Only the Broker may connect to this database (the admin always can).
        ("REVOKE ALL ON DATABASE %I FROM PUBLIC", &[&database]),
        ("GRANT CONNECT ON DATABASE %I TO %I", &[&database, role]),
        ("REVOKE CREATE ON SCHEMA public FROM PUBLIC", &[]),
        ("GRANT USAGE ON SCHEMA public TO %I", &[role]),
        // Start from nothing each time, so a right removed here is removed from the role.
        ("REVOKE ALL ON ALL TABLES IN SCHEMA public FROM %I", &[role]),
        (
            "REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM %I",
            &[role],
        ),
        // Read, add and change rows (the Broker never deletes one, but old notices: below)...
        (
            "GRANT SELECT, INSERT, UPDATE ON ALL TABLES IN SCHEMA public TO %I",
            &[role],
        ),
        // ...but only read the migration history, which it checks at start-up.
        ("REVOKE INSERT, UPDATE ON _sqlx_migrations FROM %I", &[role]),
        // ...and only add to the audit log, never rewrite it.
        ("REVOKE UPDATE ON audit_log FROM %I", &[role]),
        // ...and the ledger: money moves by adding entries, never by changing one.
        (
            "REVOKE UPDATE ON ledger_entries, ledger_lines FROM %I",
            &[role],
        ),
        // ...and the record that everything from before bindings was bound: added once.
        ("REVOKE UPDATE ON binding_backfills FROM %I", &[role]),
        // ...and of what decides where money goes, only what the Broker itself changes:
        // an instruction's progress (and its rail, when a biller gets bank details; a
        // payment abroad's exchange rate, fixed when it's sent), an account's status,
        // owner and seals (new keys). Who pays whom, how much, and an account's routing
        // details are fixed once written. (Bindings catch any change anyway; this keeps
        // the Broker's own login from making one.)
        ("REVOKE UPDATE ON payment_instructions FROM %I", &[role]),
        (
            "GRANT UPDATE (status, failure_reason, settled_rate, settled_usd_minor, batch_id, \
             rail, binding, updated_at, source_amount_minor, fx_rate, fx_mid_rate, \
             fx_margin_bps, fx_quote_id, fx_rate_source, fx_quoted_at, rate_fixed_at, \
             amount_minor, payment_date, sends_on) \
             ON payment_instructions TO %I",
            &[role],
        ),
        ("REVOKE UPDATE ON bank_accounts FROM %I", &[role]),
        (
            "GRANT UPDATE (status, owner, number_sealed, fingerprint, product_version_id, \
             reactivated_on, dormant_since, updated_at) ON bank_accounts TO %I",
            &[role],
        ),
        // ...and deposit products: a version's terms are fixed once written (new terms
        // are a new version); a product only changes whether it's offered.
        ("REVOKE UPDATE ON deposit_product_versions FROM %I", &[role]),
        ("REVOKE UPDATE ON deposit_products FROM %I", &[role]),
        (
            "GRANT UPDATE (status, updated_at) ON deposit_products TO %I",
            &[role],
        ),
        // ...and closed days: each day's interest and fees are recorded once.
        (
            "REVOKE UPDATE ON deposit_days, deposit_accruals, deposit_month_ends FROM %I",
            &[role],
        ),
        ("REVOKE UPDATE ON external_accounts FROM %I", &[role]),
        (
            "GRANT UPDATE (status, owner, number_sealed, sealed_ref, fingerprint, \
             book_fingerprint, updated_at) ON external_accounts TO %I",
            &[role],
        ),
        ("REVOKE UPDATE ON billing_accounts FROM %I", &[role]),
        (
            "GRANT UPDATE (status, owner, number_sealed, fingerprint, biller_id, updated_at) \
             ON billing_accounts TO %I",
            &[role],
        ),
        // ...and notices: their text is fixed once written; only whether they've been read
        // changes. They're the one thing the Broker removes: after 12 months.
        ("REVOKE UPDATE ON notices FROM %I", &[role]),
        ("GRANT UPDATE (read_at) ON notices TO %I", &[role]),
        ("GRANT DELETE ON notices TO %I", &[role]),
        (
            "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO %I",
            &[role],
        ),
    ];
    for (template, args) in statements {
        // Statements like these can't take bound parameters, so Postgres itself fills in
        // the template, quoting each name (%I) and value (%L): nothing is spliced in here.
        let sql: String = sqlx::query_scalar("SELECT format($1, VARIADIC $2::text[])")
            .bind(template)
            .bind(args)
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query(AssertSqlSafe(sql)).execute(&mut *tx).await?;
    }
    // The old users table (renamed when users moved to Identity) holds password hashes:
    // the Broker mustn't read it. Until an admin drops it.
    let retired: bool =
        sqlx::query_scalar("SELECT to_regclass('public.retired_users') IS NOT NULL")
            .fetch_one(&mut *tx)
            .await?;
    if retired {
        for template in [
            "REVOKE ALL ON retired_users FROM %I",
            "REVOKE ALL ON SEQUENCE retired_users_id_seq FROM %I",
        ] {
            let sql: String = sqlx::query_scalar("SELECT format($1, $2)")
                .bind(template)
                .bind(role)
                .fetch_one(&mut *tx)
                .await?;
            sqlx::query(AssertSqlSafe(sql)).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    tracing::info!(
        "role {RUNTIME_ROLE} {}: it may read, add and change rows, nothing more",
        if exists { "updated" } else { "created" }
    );
    Ok(())
}

/// The Broker's own password goes into a connection URL, so keep it to characters that
/// need no escaping there, and long enough to be a real secret.
fn check_password(password: &str) -> anyhow::Result<()> {
    let ok_chars = password
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if password.len() < 24 || !ok_chars {
        anyhow::bail!(
            "BROKER_DB_PASSWORD must be at least 24 letters, digits, - or _ \
             (generate one with `settlement-app keygen`)"
        );
    }
    Ok(())
}

/// Before serving: refuse to run with more rights than the Broker needs, or against a
/// database that `broker migrate` hasn't brought up to date.
pub async fn check_runtime(db: &PgPool) -> anyhow::Result<()> {
    let (user, superuser, createrole): (String, bool, bool) = sqlx::query_as(
        "SELECT rolname::text, rolsuper, rolcreaterole FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(db)
    .await?;
    if superuser || createrole {
        anyhow::bail!(
            "the Broker is connected to Postgres as {user}, which can administer the \
             database. Run `broker migrate` with the admin's DATABASE_URL, then start the \
             Broker with the {RUNTIME_ROLE} role's (BROKER_DB_PASSWORD)"
        );
    }
    let applied: Option<i64> =
        sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success")
            .fetch_one(db)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "can't read the migration history ({e}): run `broker migrate` first"
                )
            })?;
    let expected = MIGRATOR.iter().map(|m| m.version).max();
    if applied < expected {
        anyhow::bail!(
            "the database is missing migrations (at {}, this Broker needs {}): run `broker migrate` first",
            applied.map_or("none".into(), |v| v.to_string()),
            expected.map_or("none".into(), |v| v.to_string()),
        );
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
        assert!(check_password(&format!("{}'; DROP", "a".repeat(30))).is_err());
    }
}
