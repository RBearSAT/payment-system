//! Hashing and checking passwords: slow on purpose (argon2id, about 19 MiB and a few
//! tens of milliseconds each), so at most two run at once, and a request that can't get
//! a turn within [`HASH_WAIT`] is told to try again rather than queueing: a queue of
//! them would make everyone's sign-in time out.

use std::{sync::OnceLock, time::Duration};

use common::users;
use tokio::sync::Semaphore;

static HASHING: Semaphore = Semaphore::const_new(2);

/// The longest a request waits for a turn to hash.
pub const HASH_WAIT: Duration = Duration::from_secs(2);

/// Why a password couldn't be hashed or checked just now.
#[derive(Debug)]
pub enum Busy {
    /// Every turn is taken: try again in a moment.
    TooMany,
    Failed(String),
}

async fn turn() -> Result<tokio::sync::SemaphorePermit<'static>, Busy> {
    match tokio::time::timeout(HASH_WAIT, HASHING.acquire()).await {
        Ok(Ok(permit)) => Ok(permit),
        Ok(Err(e)) => Err(Busy::Failed(e.to_string())),
        Err(_) => {
            tracing::warn!("password checks are all busy: refused one");
            Err(Busy::TooMany)
        }
    }
}

/// Hash a new password, off the async threads.
pub async fn hash(password: String) -> Result<String, Busy> {
    let _permit = turn().await?;
    tokio::task::spawn_blocking(move || users::hash_password(&password))
        .await
        .map_err(|e| Busy::Failed(e.to_string()))?
        .map_err(|e| Busy::Failed(e.to_string()))
}

/// Check `password` against `hash`, or against a made-up hash when there's none (an
/// unknown name), so both take as long and the time taken doesn't say which it was.
pub async fn verify(hash: Option<String>, password: String) -> Result<bool, Busy> {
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
    let _permit = turn().await?;
    let ok = tokio::task::spawn_blocking(move || users::verify_password(&hash, &password))
        .await
        .map_err(|e| Busy::Failed(e.to_string()))?;
    Ok(ok && known)
}
