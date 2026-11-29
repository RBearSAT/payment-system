//! Which fingerprint key the stored fingerprints were made with.
//!
//! Fingerprints are compared with each other: a new account's with those already open
//! (duplicates), and a payee's book fingerprint with the deposits' (book payments). So
//! every stored fingerprint is made with one key at a time, the **active** one, named in
//! the one-row `fingerprint_key` table:
//!
//! - every fingerprint the Broker makes uses it ([`active`]), under a shared lock on that
//!   row, so it can't change during the transaction;
//! - a rotation (see `rotation.rs`) locks the row for itself, replaces every fingerprint,
//!   and names the new key, all in one transaction;
//! - at start-up the Broker refuses to run without the active key ([`settle`]). That's
//!   `FINGERPRINT_KEY`, or `FINGERPRINT_KEY_OLD` while a rotation is under way.

use common::sensitive::Sensitive;
use sealing::Fingerprinter;
use sqlx::{PgConnection, PgPool};

use crate::error::AppError;

/// The active key, held for the rest of the transaction it was read in.
pub struct Active<'a> {
    keys: &'a Fingerprinter,
    id: String,
}

impl Active<'_> {
    /// The fingerprint of `identity` with the active key.
    pub fn of(&self, identity: &Sensitive) -> Vec<u8> {
        self.keys
            .fingerprint_with(&self.id, identity)
            .expect("settle() made sure the active key is held")
    }
}

/// The active key, locked (shared) until the transaction `conn` is in ends.
pub async fn active<'a>(
    conn: &mut PgConnection,
    keys: &'a Fingerprinter,
) -> Result<Active<'a>, AppError> {
    let id: Option<String> = sqlx::query_scalar("SELECT active FROM fingerprint_key FOR SHARE")
        .fetch_one(conn)
        .await?;
    let id = id.ok_or_else(|| AppError::Internal("no fingerprint key is active".into()))?;
    if keys.fingerprint_with(&id, &Sensitive::new("")).is_none() {
        return Err(AppError::Internal(format!(
            "fingerprints are made with key {id}, which this Broker doesn't hold"
        )));
    }
    Ok(Active { keys, id })
}

/// At start-up: the active key, made sure of. Fingerprints from before the table named
/// one were made with the oldest key given (`FINGERPRINT_KEY_OLD` if set, else
/// `FINGERPRINT_KEY`), which is recorded. A Broker without the active key doesn't start:
/// it would let duplicates in and send book payments out by ACH.
pub async fn settle(db: &PgPool, keys: &Fingerprinter) -> anyhow::Result<String> {
    let oldest = keys
        .retired_key_ids()
        .last()
        .cloned()
        .unwrap_or_else(|| keys.key_id().to_string());
    let active: String = sqlx::query_scalar(
        "UPDATE fingerprint_key SET active = COALESCE(active, $1) RETURNING active",
    )
    .bind(&oldest)
    .fetch_one(db)
    .await?;
    if keys
        .fingerprint_with(&active, &Sensitive::new(""))
        .is_none()
    {
        anyhow::bail!(
            "the stored fingerprints were made with fingerprint key {active}, but \
             FINGERPRINT_KEY is {} and FINGERPRINT_KEY_OLD holds [{}]: give the Broker that \
             key (as FINGERPRINT_KEY_OLD while rotating)",
            keys.key_id(),
            keys.retired_key_ids().join(", ")
        );
    }
    if active != keys.key_id() {
        tracing::warn!(
            active = %active,
            new = %keys.key_id(),
            "fingerprints are still made with a retired key until the Settlement app rotates them"
        );
    } else if !keys.retired_key_ids().is_empty() {
        tracing::info!("fingerprints all use FINGERPRINT_KEY: FINGERPRINT_KEY_OLD may be removed");
    }
    Ok(active)
}
