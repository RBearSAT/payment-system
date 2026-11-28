//! Payments abroad left pending too long are cancelled: their quoted rate is too old.
//!
//! A payment abroad is quoted when it's made, and the Bank pays the currency at whatever
//! rate the correspondent deals when the file goes out, so the longer it waits the more
//! the two drift apart. Every `FX_EXPIRY_SECONDS` (60), the Broker cancels each payment
//! abroad still `pending` (not yet in a file) after `FX_PENDING_HOURS` (24; 0 turns this
//! off): its hold is released, the reason is kept with it, and the audit log records it as
//! the Broker's own. The customer gets a new quote and makes it again.

use std::time::Duration;

use sqlx::PgPool;

use crate::error::AppError;

pub const DEFAULT_PENDING_HOURS: u32 = 24;
pub const MAX_PENDING_HOURS: u32 = 720;
pub const DEFAULT_EVERY_SECONDS: u64 = 60;
/// At most this many in one round (the rest go in the next).
const MAX_PER_ROUND: i64 = 500;

/// Why it was cancelled, as kept with it.
pub fn reason(hours: u32) -> String {
    format!(
        "expired: still pending after {hours} h, so its quoted rate is too old; get a new quote and make it again"
    )
}

/// Cancel the payments abroad pending longer than `hours`. Returns how many.
pub async fn expire(db: &PgPool, hours: u32) -> Result<usize, AppError> {
    let mut tx = db.begin().await?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM payment_instructions
         WHERE status = 'pending' AND rail IN ('bacs', 'sepa', 'wire')
           AND created_at < now() - make_interval(hours => $1)
         ORDER BY id
         LIMIT $2
         FOR UPDATE SKIP LOCKED",
    )
    .bind(hours as i32)
    .bind(MAX_PER_ROUND)
    .fetch_all(&mut *tx)
    .await?;
    if ids.is_empty() {
        return Ok(0);
    }
    let why = reason(hours);
    sqlx::query(
        "UPDATE payment_instructions SET status = 'cancelled', failure_reason = $2, updated_at = now()
         WHERE id = ANY($1)",
    )
    .bind(&ids)
    .bind(&why)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO audit_log (actor, via, action, target, detail)
         SELECT 'broker', 'broker', 'instruction.status', 'instruction ' || id,
                'pending → cancelled: ' || $2
         FROM unnest($1::bigint[]) AS id ORDER BY id",
    )
    .bind(&ids)
    .bind(&why)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!(
        count = ids.len(),
        hours,
        "expired payments abroad left pending"
    );
    Ok(ids.len())
}

/// Expire, every `every`, forever.
pub async fn run(db: PgPool, hours: u32, every: Duration) {
    let mut ticks = tokio::time::interval(every);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(e) = expire(&db, hours).await {
            tracing::warn!("couldn't expire payments abroad left pending: {e}");
        }
    }
}
