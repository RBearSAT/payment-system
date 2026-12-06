//! Customer notices (`common::notices`): what the Bank tells a person about their own
//! accounts and payments.
//!
//! | Method | Path                  | What                                                  |
//! |--------|-----------------------|-------------------------------------------------------|
//! | GET    | `/v1/notices?limit=`  | The signed-in person's notices, newest first, and the unread count |
//! | GET    | `/v1/notices/unread`  | Just the unread count (every page's header asks)      |
//! | POST   | `/v1/notices/read`    | `{up_to}`: theirs up to that one are read             |
//!
//! Notices are personal: everyone, admins too, sees only their own. Each is written by
//! the code that makes the change it tells of, in the same transaction (so a notice never
//! tells of something that didn't happen): [`tell`], [`payment_failed`] and
//! [`statements_ready`]. Their text names accounts by reference, never by number. The
//! Broker removes notices older than [`KEEP_MONTHS`] as it closes the days ([`prune`]).

use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    middleware,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use common::notices::{
    KEEP_MONTHS, MAX_NOTICES, MarkRead, Notice, NoticeKind, Notices, UnreadCount,
};
use serde::Deserialize;
use sqlx::PgConnection;

use crate::{
    AppState,
    auth::{self, Actor},
    error::AppError,
};

/// The longest a notice's text may be (the table checks it too).
const MAX_MESSAGE: usize = 500;

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/notices", get(list))
        .route("/v1/notices/unread", get(unread))
        .route("/v1/notices/read", post(mark_read))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

/// `text`, cut to [`MAX_MESSAGE`] characters (on a character boundary).
fn bounded(text: &str) -> String {
    match text.char_indices().nth(MAX_MESSAGE) {
        Some((at, _)) => text[..at].to_string(),
        None => text.to_string(),
    }
}

/// Tell `owner` something about `account_ref` (and `instruction_id`), as part of the
/// change being made on `conn`.
pub async fn tell(
    conn: &mut PgConnection,
    owner: &str,
    kind: NoticeKind,
    account_ref: Option<&str>,
    instruction_id: Option<i64>,
    message: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO notices (owner, kind, account_ref, instruction_id, message)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(owner)
    .bind(kind.as_str())
    .bind(account_ref)
    .bind(instruction_id)
    .bind(bounded(message))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Payment `id` failed (it couldn't be sent, or the bank said so) because of `why`: tell
/// whoever submitted it, and the owner of the account it was to come from if that's
/// someone else.
pub async fn payment_failed(conn: &mut PgConnection, id: i64, why: &str) -> Result<(), AppError> {
    let payment: Option<(String, i64, String, String)> = sqlx::query_as(
        "SELECT debtor_account, amount_minor, currency, submitted_by
         FROM payment_instructions WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((debtor, amount, currency, submitted_by)) = payment else {
        return Ok(());
    };
    let message = format!(
        "Payment #{id} of {} {currency} from {debtor} failed: {why}",
        common::money::format_amount(amount, &currency)
    );
    let mut people: Vec<String> = sqlx::query_scalar(
        "SELECT owner FROM bank_accounts WHERE account_ref = $1
         UNION SELECT owner FROM external_accounts WHERE account_ref = $1",
    )
    .bind(&debtor)
    .fetch_all(&mut *conn)
    .await?;
    if !people.contains(&submitted_by) {
        people.push(submitted_by);
    }
    for person in &people {
        tell(
            conn,
            person,
            NoticeKind::PaymentFailed,
            Some(&debtor),
            Some(id),
            &message,
        )
        .await?;
    }
    Ok(())
}

/// The month ending `ends` (whose name is `month`, "November 2026") is closed: every
/// account at the Bank that's open, and was opened before it ended, has its statement
/// ready. Once per account and month, however often a month end runs.
pub async fn statements_ready(
    conn: &mut PgConnection,
    month: &str,
    ends: DateTime<Utc>,
) -> Result<u64, AppError> {
    let told = sqlx::query(
        "INSERT INTO notices (owner, kind, account_ref, message)
         SELECT owner, 'statement', account_ref,
                'Your statement for ' || account_ref || ' for ' || $1 || ' is ready.'
         FROM bank_accounts
         WHERE status <> 'closed' AND created_at < $2
         ON CONFLICT (account_ref, message) WHERE kind = 'statement' DO NOTHING",
    )
    .bind(month)
    .bind(ends)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(told)
}

/// Remove notices older than [`KEEP_MONTHS`], by the clock (not the Bank's today, which
/// only a test moves: so moving it a year on doesn't remove what was just written).
pub async fn prune(conn: &mut PgConnection) -> Result<u64, AppError> {
    let removed =
        sqlx::query("DELETE FROM notices WHERE created_at < now() - make_interval(months => $1)")
            .bind(KEEP_MONTHS)
            .execute(&mut *conn)
            .await?
            .rows_affected();
    if removed > 0 {
        tracing::info!(removed, "old notices removed");
    }
    Ok(removed)
}

#[derive(Deserialize)]
struct ListQuery {
    limit: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    kind: String,
    account_ref: Option<String>,
    instruction_id: Option<i64>,
    message: String,
    created_at: DateTime<Utc>,
    read_at: Option<DateTime<Utc>>,
}

impl TryFrom<Row> for Notice {
    type Error = AppError;

    fn try_from(r: Row) -> Result<Self, AppError> {
        Ok(Notice {
            id: r.id,
            kind: NoticeKind::parse(&r.kind)
                .ok_or_else(|| AppError::Internal(format!("unknown notice kind {}", r.kind)))?,
            account_ref: r.account_ref,
            instruction_id: r.instruction_id,
            message: r.message,
            created_at: r.created_at,
            read: r.read_at.is_some(),
        })
    }
}

async fn count_unread(conn: &mut PgConnection, owner: &str) -> Result<i64, AppError> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM notices WHERE owner = $1 AND read_at IS NULL")
            .bind(owner)
            .fetch_one(&mut *conn)
            .await?,
    )
}

/// The signed-in person's own: a service (Settlement) has none.
fn whose(actor: &Actor) -> Result<&str, AppError> {
    actor
        .user()
        .map_err(|_| AppError::Forbidden("notices belong to a signed-in person".into()))
}

async fn list(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Notices>, AppError> {
    let owner = whose(&actor)?;
    let limit = q.limit.unwrap_or(MAX_NOTICES);
    if !(1..=MAX_NOTICES).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "limit must be between 1 and {MAX_NOTICES}"
        )));
    }
    let mut conn = s.db.acquire().await?;
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, kind, account_ref, instruction_id, message, created_at, read_at
         FROM notices WHERE owner = $1 ORDER BY id DESC LIMIT $2",
    )
    .bind(owner)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    let notices = rows
        .into_iter()
        .map(Notice::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    let unread = count_unread(&mut conn, owner).await?;
    Ok(Json(Notices { notices, unread }))
}

async fn unread(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<UnreadCount>, AppError> {
    let owner = whose(&actor)?;
    let mut conn = s.db.acquire().await?;
    Ok(Json(UnreadCount {
        unread: count_unread(&mut conn, owner).await?,
    }))
}

async fn mark_read(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(body): Json<MarkRead>,
) -> Result<Json<UnreadCount>, AppError> {
    let owner = whose(&actor)?;
    if body.up_to < 1 {
        return Err(AppError::BadRequest("up_to must be a notice's id".into()));
    }
    let mut conn = s.db.acquire().await?;
    sqlx::query(
        "UPDATE notices SET read_at = now()
         WHERE owner = $1 AND id <= $2 AND read_at IS NULL",
    )
    .bind(owner)
    .bind(body.up_to)
    .execute(&mut *conn)
    .await?;
    Ok(Json(UnreadCount {
        unread: count_unread(&mut conn, owner).await?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_cut_on_a_character() {
        assert_eq!(bounded("short"), "short");
        let long = "é".repeat(MAX_MESSAGE + 10);
        let cut = bounded(&long);
        assert_eq!(cut.chars().count(), MAX_MESSAGE);
    }
}
