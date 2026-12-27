//! Sessions: one row per signed-in browser, found by the token in its cookie.
//!
//! The token is 32 random bytes (base64url, 43 characters) and lives only in the
//! browser's `__Host-session` cookie; the table keeps its SHA-256. A session is good
//! while it isn't revoked, hasn't expired, its user is active, and it began after their
//! last password change. Each use moves its expiry to [`IDLE`] from then: 20 minutes
//! since the last activity, but never past [`MAX_AGE`] (12 hours) after it began, when
//! the user signs in again however busy the session has been. To save a database write on every click, `last_seen_at` is
//! written at most once per [`TOUCH_EVERY`], so a session can end up to that much
//! sooner than 20 minutes after the very last click.
//!
//! [`sweep`] deletes expired and stale sessions (and expired sign-ins waiting for their
//! code, `pending.rs`) every [`SWEEP_EVERY`]; until then such a row can't be used anyway,
//! because every lookup checks the same conditions.

use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use common::users::Role;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use zeroize::Zeroizing;

use crate::audit;

/// The cookie's name. `__Host-` makes the browser insist on Secure, Path=/ and no
/// Domain, so no other site (or subdomain) can set or read it.
pub const COOKIE: &str = "__Host-session";
/// A session ends this long after it was last used.
pub const IDLE: Duration = Duration::from_secs(20 * 60);
/// And this long after it began, however busy: a stolen cookie can't be kept alive.
pub const MAX_AGE: Duration = Duration::from_secs(12 * 60 * 60);
/// `last_seen_at` is written at most this often per session.
pub const TOUCH_EVERY: Duration = Duration::from_secs(60);
/// How often expired and stale sessions are deleted.
pub const SWEEP_EVERY: Duration = Duration::from_secs(30 * 60);
/// Postgres advisory-lock key, so only one Identity replica sweeps at a time.
const SWEEP_LOCK: i64 = 0x1D3_5E55;

/// Conditions for a usable session, on `sessions s JOIN users u`.
/// The `created_at` check also covers sessions from before [`MAX_AGE`] capped `expires_at`.
const USABLE: &str = "s.revoked_at IS NULL AND s.expires_at > now() AND u.active \
                      AND s.created_at >= u.password_changed_at \
                      AND s.created_at > now() - interval '12 hours'";

/// A fresh session token for a cookie.
pub fn new_token() -> Zeroizing<String> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes).expect("the operating system's random numbers");
    Zeroizing::new(URL_SAFE_NO_PAD.encode(*bytes))
}

/// Whether `token` could be one of ours (anything else isn't looked up).
pub fn plausible(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn idle_seconds() -> f64 {
    IDLE.as_secs_f64()
}

/// A usable session and who it belongs to.
#[derive(Debug, Clone)]
pub struct Session {
    pub id: i64,
    pub user_id: i64,
    pub user: String,
    pub role: Role,
    pub expires_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct SessionRow {
    id: i64,
    user_id: i64,
    name: String,
    role: String,
    expires_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
}

/// Start a session for `user_id`; the token goes in the cookie and nowhere else.
///
/// `as_of`: when the password they signed in with was set. No session is started (`None`)
/// if they've been disabled or their password has changed since. Their row is locked while
/// the session is added, so a reset happening at the same moment either comes first (and
/// this refuses) or waits, then ends this session with the rest. Without `as_of` (they've
/// just changed it themselves) that isn't checked.
pub async fn start(
    db: &PgPool,
    user_id: i64,
    user: &str,
    client_ip: Option<&str>,
    user_agent: Option<&str>,
    how: Option<&str>,
    as_of: Option<DateTime<Utc>>,
) -> Result<Option<Zeroizing<String>>, sqlx::Error> {
    let token = new_token();
    let mut tx = db.begin().await?;
    let id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO sessions (token_hash, user_id, expires_at, client_ip, user_agent)
         SELECT $1, u.id, now() + make_interval(secs => $3), $4, $5
         FROM users u
         WHERE u.id = $2
           AND ($6::timestamptz IS NULL OR (u.active AND u.password_changed_at = $6))
         FOR SHARE
         RETURNING id",
    )
    .bind(hash(&token))
    .bind(user_id)
    .bind(idle_seconds())
    .bind(client_ip.map(|ip| truncate(ip, 64)))
    .bind(user_agent.map(|ua| truncate(ua, 256)))
    .bind(as_of)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else {
        return Ok(None);
    };
    audit::record(
        &mut tx,
        user,
        "session.start",
        &format!("session {id}"),
        &match how {
            Some(how) => format!(
                "signed in from {} with {how}",
                client_ip.unwrap_or("an unknown address")
            ),
            None => format!(
                "signed in from {}",
                client_ip.unwrap_or("an unknown address")
            ),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Some(token))
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// The usable session `token` belongs to, if any, counting this as activity.
pub async fn find(db: &PgPool, token: &str) -> Result<Option<Session>, sqlx::Error> {
    if !plausible(token) {
        return Ok(None);
    }
    let row = sqlx::query_as::<_, SessionRow>(sqlx::AssertSqlSafe(format!(
        "SELECT s.id, s.user_id, u.name, u.role, s.expires_at, s.last_seen_at
         FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = $1 AND {USABLE}"
    )))
    .bind(hash(token))
    .fetch_optional(db)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let Some(role) = Role::parse(&row.role) else {
        return Ok(None);
    };
    let mut expires_at = row.expires_at;
    let stale =
        Utc::now() - row.last_seen_at > chrono::Duration::from_std(TOUCH_EVERY).unwrap_or_default();
    if stale {
        // Still usable as of the SELECT; the WHERE keeps a session revoked meanwhile revoked.
        let moved: Option<DateTime<Utc>> = sqlx::query_scalar(
            "UPDATE sessions SET last_seen_at = now(),
                 expires_at = LEAST(now() + make_interval(secs => $2),
                                    created_at + make_interval(secs => $3))
             WHERE id = $1 AND revoked_at IS NULL AND expires_at > now()
             RETURNING expires_at",
        )
        .bind(row.id)
        .bind(idle_seconds())
        .bind(MAX_AGE.as_secs_f64())
        .fetch_optional(db)
        .await?;
        match moved {
            Some(t) => expires_at = t,
            None => return Ok(None),
        }
    }
    Ok(Some(Session {
        id: row.id,
        user_id: row.user_id,
        user: row.name,
        role,
        expires_at,
    }))
}

/// Sign out: revoke the session `token` belongs to.
pub async fn end(db: &PgPool, token: &str) -> Result<Option<String>, sqlx::Error> {
    if !plausible(token) {
        return Ok(None);
    }
    let mut tx = db.begin().await?;
    let ended: Option<(i64, String)> = sqlx::query_as(
        "UPDATE sessions s SET revoked_at = now() FROM users u
         WHERE u.id = s.user_id AND s.token_hash = $1 AND s.revoked_at IS NULL
         RETURNING s.id, u.name",
    )
    .bind(hash(token))
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((id, user)) = &ended {
        audit::record(
            &mut tx,
            user,
            "session.end",
            &format!("session {id}"),
            "signed out",
        )
        .await?;
    }
    tx.commit().await?;
    Ok(ended.map(|(_, user)| user))
}

/// Revoke `user_id`'s sessions, all of them or all but `except`. Returns how many.
pub async fn end_all(
    conn: &mut PgConnection,
    user_id: i64,
    except: Option<i64>,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE sessions SET revoked_at = now()
         WHERE user_id = $1 AND revoked_at IS NULL AND ($2::bigint IS NULL OR id <> $2)",
    )
    .bind(user_id)
    .bind(except)
    .execute(conn)
    .await?
    .rows_affected())
}

/// Revoke one of `user_id`'s own sessions (from their account page). False if it
/// isn't theirs or was already over.
pub async fn end_one(
    db: &PgPool,
    user_id: i64,
    user: &str,
    session_id: i64,
) -> Result<bool, sqlx::Error> {
    let mut tx = db.begin().await?;
    let ended = sqlx::query(
        "UPDATE sessions SET revoked_at = now()
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
    )
    .bind(session_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if ended {
        audit::record(
            &mut tx,
            user,
            "session.end",
            &format!("session {session_id}"),
            "ended from the account page",
        )
        .await?;
    }
    tx.commit().await?;
    Ok(ended)
}

/// One of a person's sessions, for their account page.
#[derive(sqlx::FromRow)]
pub struct Listed {
    pub id: i64,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub client_ip: Option<String>,
    pub user_agent: Option<String>,
}

/// `user_id`'s usable sessions, newest first.
pub async fn list(db: &PgPool, user_id: i64) -> Result<Vec<Listed>, sqlx::Error> {
    sqlx::query_as::<_, Listed>(sqlx::AssertSqlSafe(format!(
        "SELECT s.id, s.created_at, s.last_seen_at, s.client_ip, s.user_agent
         FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.user_id = $1 AND {USABLE}
         ORDER BY s.last_seen_at DESC"
    )))
    .bind(user_id)
    .fetch_all(db)
    .await
}

/// Delete every expired or stale session. `None` when another replica is sweeping.
pub async fn sweep(db: &PgPool) -> Result<Option<u64>, sqlx::Error> {
    let mut tx = db.begin().await?;
    let mine: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(SWEEP_LOCK)
        .fetch_one(&mut *tx)
        .await?;
    if !mine {
        return Ok(None);
    }
    let removed = sqlx::query(
        "DELETE FROM sessions s USING users u
         WHERE u.id = s.user_id
           AND (s.expires_at <= now() OR s.revoked_at IS NOT NULL OR NOT u.active
                OR s.created_at < u.password_changed_at
                OR s.created_at <= now() - interval '12 hours')",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // Sign-ins that never got their code, or never finished setting up.
    sqlx::query("DELETE FROM pending_sign_ins WHERE expires_at <= now()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(removed))
}

/// Sweep now, then every [`SWEEP_EVERY`], for as long as Identity runs.
pub fn spawn_sweeper(db: PgPool) {
    tokio::spawn(async move {
        let mut every = tokio::time::interval(SWEEP_EVERY);
        loop {
            every.tick().await;
            match sweep(&db).await {
                Ok(Some(n)) => tracing::info!(removed = n, "session sweep"),
                Ok(None) => tracing::info!("session sweep skipped: another replica is sweeping"),
                Err(e) => tracing::warn!("session sweep failed: {e}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens() {
        let a = new_token();
        let b = new_token();
        assert_ne!(*a, *b);
        assert!(plausible(&a));
        assert_eq!(hash(&a).len(), 32);
        assert!(!plausible("short"));
        assert!(!plausible(&format!("{}!", &a[..42])));
    }

    #[test]
    fn limits() {
        assert_eq!(IDLE.as_secs(), 1200);
        assert_eq!(SWEEP_EVERY.as_secs(), 1800);
        // The SQL spells MAX_AGE out ('12 hours'): keep the two the same.
        assert_eq!(MAX_AGE.as_secs(), 12 * 3600);
        assert!(USABLE.contains("interval '12 hours'"));
    }
}
