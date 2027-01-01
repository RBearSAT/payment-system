//! Sign-in limits, stored in Identity's database so a restart does not clear them.
//! The rules are [`common::throttle`]; this module only keeps the counters.
//!
//! A name that can't be a user shares one counter per address (`*`), so a flood of
//! made-up names can't fill the table. An address longer than 64 characters, or one
//! with a control character, is refused and not stored.
//!
//! Locks are always the address row, then the name row. A database error refuses the
//! attempt (fail closed) and is logged here, not shown.

use std::time::Duration;

use chrono::{DateTime, Utc};
use common::{throttle, users::valid_name};
use sqlx::PgPool;

/// The name stored for an attempt that isn't a real user name.
const OTHER_NAMES: &str = "*";

/// An attempt that was let through. Pass it to [`clear`] when the sign-in goes through.
pub struct Attempt {
    name: String,
    client: String,
}

/// Why an attempt was not let through.
pub enum Block {
    /// Try again after this long.
    Wait(Duration),
    /// The counters couldn't be kept. The attempt is refused.
    Unavailable,
}

/// Let an attempt through, counting it now, or say why not.
pub async fn start(db: &PgPool, name: &str, client: &str) -> Result<Attempt, Block> {
    let name = name_key(name);
    let Some(client) = client_key(client) else {
        return Err(Block::Wait(throttle::CLIENT_WINDOW));
    };
    match record(db, &name, client).await {
        Ok(()) => Ok(Attempt {
            name,
            client: client.to_string(),
        }),
        Err(RecordError::Wait(wait)) => Err(Block::Wait(wait)),
        Err(RecordError::Database(e)) => {
            tracing::error!("can't record a sign-in attempt: {e}");
            Err(Block::Unavailable)
        }
    }
}

/// The sign-in went through: clear that name's strikes and give the address its try back.
/// A failure here leaves the strikes in place; the sign-in itself still stands.
pub async fn clear(db: &PgPool, attempt: Attempt) {
    forget(db, &attempt.name, &attempt.client).await;
}

/// A sign-in that finishes on a later request. `name` and `client` are what was passed
/// to [`start`], so the stored keys (an invalid name is `*`) match.
pub async fn forgive(db: &PgPool, name: &str, client: &str) {
    let name = name_key(name);
    let Some(client) = client_key(client) else {
        return;
    };
    forget(db, &name, client).await;
}

async fn forget(db: &PgPool, name: &str, client: &str) {
    if let Err(e) = credit(db, name, client).await {
        tracing::error!("can't clear a sign-in limit: {e}");
    }
}

fn name_key(name: &str) -> String {
    if valid_name(name) {
        name.to_string()
    } else {
        OTHER_NAMES.to_string()
    }
}

fn client_key(client: &str) -> Option<&str> {
    if (1..=64).contains(&client.len()) && client.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        Some(client)
    } else {
        None
    }
}

enum RecordError {
    Wait(Duration),
    Database(sqlx::Error),
}

impl From<sqlx::Error> for RecordError {
    fn from(e: sqlx::Error) -> Self {
        Self::Database(e)
    }
}

async fn record(db: &PgPool, name: &str, client: &str) -> Result<(), RecordError> {
    let mut tx = db.begin().await?;
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    prune(&mut tx, now).await?;
    // Insert a zero row so the lock below has something to take, then decide.
    sqlx::query(
        "INSERT INTO sign_in_client_strikes (client, strikes, since, last_at) \
         VALUES ($1, 0, $2, $2) ON CONFLICT (client) DO NOTHING",
    )
    .bind(client)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO sign_in_name_strikes (name, client, strikes, last_at) \
         VALUES ($1, $2, 0, $3) ON CONFLICT (name, client) DO NOTHING",
    )
    .bind(name)
    .bind(client)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    let (client_count, since, _last): (i32, DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
        "SELECT strikes, since, last_at FROM sign_in_client_strikes WHERE client = $1 FOR UPDATE",
    )
    .bind(client)
    .fetch_one(&mut *tx)
    .await?;
    let (name_count, name_last): (i32, DateTime<Utc>) = sqlx::query_as(
        "SELECT strikes, last_at FROM sign_in_name_strikes \
         WHERE name = $1 AND client = $2 FOR UPDATE",
    )
    .bind(name)
    .bind(client)
    .fetch_one(&mut *tx)
    .await?;
    // A counter outside its range is refused. Treating it as zero would allow the attempt.
    let name_count = match u32::try_from(name_count) {
        Ok(n) => n,
        Err(_) => {
            tracing::error!("a sign-in counter is out of range");
            tx.rollback().await?;
            return Err(RecordError::Wait(throttle::NAME_PAUSE));
        }
    };
    let client_count = match u32::try_from(client_count) {
        Ok(n) => n,
        Err(_) => {
            tracing::error!("a sign-in counter is out of range");
            tx.rollback().await?;
            return Err(RecordError::Wait(throttle::CLIENT_WINDOW));
        }
    };
    let ago = |at: DateTime<Utc>| (now - at).to_std().unwrap_or_default();
    let counted = match throttle::admit(
        Some(throttle::NameStrikes {
            count: name_count,
            last_ago: ago(name_last),
        }),
        Some(throttle::ClientStrikes {
            count: client_count,
            since_ago: ago(since),
            last_ago: Duration::ZERO,
        }),
    ) {
        Ok(counted) => counted,
        Err(wait) => {
            // The zero rows inserted above go away with the transaction.
            tx.rollback().await?;
            return Err(RecordError::Wait(wait));
        }
    };
    let client_store = match i32::try_from(counted.client_count) {
        Ok(n) if (0..=1_000_000).contains(&n) => n,
        _ => {
            tracing::error!("a sign-in counter is out of range");
            tx.rollback().await?;
            return Err(RecordError::Wait(throttle::CLIENT_WINDOW));
        }
    };
    let name_store = match i32::try_from(counted.name_count) {
        Ok(n) if (0..=1_000_000).contains(&n) => n,
        _ => {
            tracing::error!("a sign-in counter is out of range");
            tx.rollback().await?;
            return Err(RecordError::Wait(throttle::NAME_PAUSE));
        }
    };
    sqlx::query(
        "UPDATE sign_in_client_strikes SET strikes = $2, \
         since = CASE WHEN $3 THEN $4 ELSE since END, last_at = $4 WHERE client = $1",
    )
    .bind(client)
    .bind(client_store)
    .bind(counted.client_window_reset)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE sign_in_name_strikes SET strikes = $3, last_at = $4 \
         WHERE name = $1 AND client = $2",
    )
    .bind(name)
    .bind(client)
    .bind(name_store)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn prune(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let names: i64 = sqlx::query_scalar("SELECT count(*) FROM sign_in_name_strikes")
        .fetch_one(&mut **tx)
        .await?;
    let clients: i64 = sqlx::query_scalar("SELECT count(*) FROM sign_in_client_strikes")
        .fetch_one(&mut **tx)
        .await?;
    if names.saturating_add(clients) < throttle::PRUNE_AT {
        return Ok(());
    }
    let forget = chrono::Duration::from_std(throttle::FORGET_AFTER).unwrap_or_default();
    let cutoff = now - forget;
    // Address rows first, then name rows: the same order as recording an attempt.
    sqlx::query("DELETE FROM sign_in_client_strikes WHERE last_at < $1")
        .bind(cutoff)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM sign_in_name_strikes WHERE last_at < $1")
        .bind(cutoff)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn credit(db: &PgPool, name: &str, client: &str) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    // Address row first, then the name row: the same order as recording an attempt.
    sqlx::query("SELECT strikes FROM sign_in_client_strikes WHERE client = $1 FOR UPDATE")
        .bind(client)
        .fetch_optional(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sign_in_name_strikes WHERE name = $1 AND client = $2")
        .bind(name)
        .bind(client)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE sign_in_client_strikes SET strikes = GREATEST(strikes - 1, 0) WHERE client = $1",
    )
    .bind(client)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
