//! Identity's audit log: sign-ins, sign-outs, users and passwords. A row is written in
//! the same transaction as its change, and never holds a password or a session token.

use sqlx::PgConnection;

/// Add a row for a change `actor` just made.
pub async fn record(
    conn: &mut PgConnection,
    actor: &str,
    action: &str,
    target: &str,
    detail: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO audit_log (actor, action, target, detail) VALUES ($1, $2, $3, $4)")
        .bind(actor)
        .bind(action)
        .bind(target)
        .bind(detail)
        .execute(conn)
        .await?;
    Ok(())
}
