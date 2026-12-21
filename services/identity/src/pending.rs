//! Sign-ins waiting for their code: a row per browser between the name-and-password page
//! and the code page (stage `code`), and while someone with a setup code scans their new
//! secret (stage `setup`). Found by the random token in the browser's `__Host-signin`
//! cookie; the table keeps its SHA-256. A `code` row is used once (deleted as it's
//! read); a `setup` row stays until it's done, for at most [`SETUP_TRIES`] wrong codes.
//! Expired rows are swept with the sessions.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use zeroize::Zeroizing;

use crate::sessions::{hash, new_token, plausible};

/// The cookie's name (`__Host-`: Secure, Path=/ and no Domain, as the session's).
pub const COOKIE: &str = "__Host-signin";
/// How long the code page waits for its code.
pub const CODE_TTL: Duration = Duration::from_secs(5 * 60);
/// How long setting up may take.
pub const SETUP_TTL: Duration = Duration::from_secs(10 * 60);
/// Wrong codes allowed while setting up, before starting again.
pub const SETUP_TRIES: i32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Code,
    Setup,
}

impl Stage {
    fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Setup => "setup",
        }
    }
}

/// A waiting sign-in.
#[derive(sqlx::FromRow)]
pub struct Pending {
    pub id: i64,
    pub user_id: Option<i64>,
    pub name: String,
    pub password_ok: bool,
    pub back_to: String,
    pub client_ip: Option<String>,
    pub new_secret: Option<Vec<u8>>,
    pub setup_hash: Option<Vec<u8>>,
    /// The user's `password_changed_at` when their password was checked: the sign-in is
    /// only good while it's still that.
    pub credentials_as_of: Option<DateTime<Utc>>,
}

/// What a new waiting sign-in holds.
pub struct New<'a> {
    pub stage: Stage,
    pub user_id: Option<i64>,
    pub name: &'a str,
    pub password_ok: bool,
    pub back_to: &'a str,
    pub client_ip: Option<&'a str>,
    pub new_secret: Option<&'a [u8]>,
    pub setup_hash: Option<&'a [u8]>,
    pub credentials_as_of: Option<DateTime<Utc>>,
}

/// Keep a waiting sign-in; its token is for the cookie and nowhere else.
pub async fn create(db: &PgPool, new: New<'_>) -> Result<Zeroizing<String>, sqlx::Error> {
    let token = new_token();
    let ttl = match new.stage {
        Stage::Code => CODE_TTL,
        Stage::Setup => SETUP_TTL,
    };
    sqlx::query(
        "INSERT INTO pending_sign_ins
             (token_hash, stage, user_id, name, password_ok, back_to, client_ip,
              new_secret, setup_hash, credentials_as_of, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now() + make_interval(secs => $11))",
    )
    .bind(hash(&token))
    .bind(new.stage.as_str())
    .bind(new.user_id)
    .bind(new.name.chars().take(64).collect::<String>())
    .bind(new.password_ok)
    .bind(new.back_to)
    .bind(
        new.client_ip
            .map(|ip| ip.chars().take(64).collect::<String>()),
    )
    .bind(new.new_secret)
    .bind(new.setup_hash)
    .bind(new.credentials_as_of)
    .bind(ttl.as_secs_f64())
    .execute(db)
    .await?;
    Ok(token)
}

const COLUMNS: &str = "id, user_id, name, password_ok, back_to, client_ip, new_secret, setup_hash, \
    credentials_as_of";

/// The waiting sign-in `token` is for, at `stage`, removed as it's read: it can't be
/// used twice, whatever happens next.
pub async fn take(db: &PgPool, token: &str, stage: Stage) -> Result<Option<Pending>, sqlx::Error> {
    if !plausible(token) {
        return Ok(None);
    }
    sqlx::query_as::<_, Pending>(sqlx::AssertSqlSafe(format!(
        "DELETE FROM pending_sign_ins
         WHERE token_hash = $1 AND stage = $2 AND expires_at > now()
         RETURNING {COLUMNS}"
    )))
    .bind(hash(token))
    .bind(stage.as_str())
    .fetch_optional(db)
    .await
}

/// The waiting sign-in `token` is for, at `stage`, left in place.
pub async fn peek(db: &PgPool, token: &str, stage: Stage) -> Result<Option<Pending>, sqlx::Error> {
    if !plausible(token) {
        return Ok(None);
    }
    sqlx::query_as::<_, Pending>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM pending_sign_ins
         WHERE token_hash = $1 AND stage = $2 AND expires_at > now()"
    )))
    .bind(hash(token))
    .bind(stage.as_str())
    .fetch_optional(db)
    .await
}

/// Count a wrong code against waiting sign-in `id`; once there have been
/// [`SETUP_TRIES`], it's removed and false is returned.
pub async fn wrong_try(db: &PgPool, id: i64) -> Result<bool, sqlx::Error> {
    let tries: Option<i32> = sqlx::query_scalar(
        "UPDATE pending_sign_ins SET tries = tries + 1 WHERE id = $1 RETURNING tries",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    match tries {
        Some(n) if n < SETUP_TRIES => Ok(true),
        _ => {
            remove(db, id).await?;
            Ok(false)
        }
    }
}

pub async fn remove(db: &PgPool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM pending_sign_ins WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits() {
        assert_eq!(CODE_TTL.as_secs(), 300);
        assert_eq!(SETUP_TTL.as_secs(), 600);
        assert!(COOKIE.starts_with("__Host-"));
    }
}
