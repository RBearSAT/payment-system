//! Monthly statements (`common::statements`) for the Bank's own accounts, deposits and
//! credit cards: the account's owner, or an admin.
//!
//! | Method | Path                                          | What                               |
//! |--------|-----------------------------------------------|------------------------------------|
//! | GET    | `/v1/bank-accounts/{id}/statements`           | Its months, newest first           |
//! | GET    | `/v1/bank-accounts/{id}/statements/{YYYY-MM}` | One month's statement              |
//!
//! A month runs from the start of its first day to the end of its last, US Eastern, by
//! each ledger entry's `at`; a month end's interest and fee are dated at the very end of
//! its last day, so they're on that month's statement. Lines are listed in the order
//! they were dated, each with the balance after it.

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    middleware,
    routing::get,
};
use chrono::NaiveDate;
use common::{
    accounts::{Account, AccountFamily, AccountKind},
    dates,
    ledger::StatementLine,
    statements::{
        DailyBalances, MAX_LINES, MonthlyStatement, StatementMonth, StatementMonths, month_bounds,
        month_key, parse_month,
    },
};
use sqlx::PgConnection;

use crate::{
    AppState, accounts,
    auth::{self, Actor},
    error::AppError,
};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/bank-accounts/{id}/statements", get(months))
        .route("/v1/bank-accounts/{id}/statements/{month}", get(month))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

/// The most months listed: about 30 years.
const MAX_MONTHS: usize = 360;

/// The month the account opened in, US Eastern.
fn opened(account: &Account) -> NaiveDate {
    month_bounds(dates::eastern_date(account.created_at)).0
}

/// Whether the Broker has closed `day` (and so, for a month's last day, its month end).
async fn day_closed(conn: &mut PgConnection, day: NaiveDate) -> Result<bool, AppError> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM deposit_days WHERE day = $1)")
            .bind(day)
            .fetch_one(conn)
            .await?,
    )
}

async fn period(
    conn: &mut PgConnection,
    first: NaiveDate,
    today: NaiveDate,
) -> Result<StatementMonth, AppError> {
    let (first_day, last_day) = month_bounds(first);
    let is_final = last_day < today && day_closed(conn, last_day).await?;
    Ok(StatementMonth {
        month: month_key(first_day),
        first_day,
        last_day,
        is_final,
    })
}

async fn months(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<StatementMonths>, AppError> {
    let scope = actor.scope()?;
    let mut conn = s.db.acquire().await?;
    let account = accounts::load(&mut conn, AccountFamily::Bank, id, &scope).await?;
    let today = dates::today();
    let start = opened(&account);
    let mut out = Vec::new();
    let mut m = month_bounds(today).0;
    while m >= start && out.len() < MAX_MONTHS {
        out.push(period(&mut conn, m, today).await?);
        let Some(prev) = m.checked_sub_months(chrono::Months::new(1)) else {
            break;
        };
        m = prev;
    }
    Ok(Json(StatementMonths { months: out }))
}

#[derive(sqlx::FromRow)]
struct Totals {
    opening: i64,
    closing: i64,
    credits: i64,
    debits: i64,
    interest: i64,
    fees: i64,
    lines: i64,
}

#[derive(sqlx::FromRow)]
struct Line {
    entry_id: i64,
    at: chrono::DateTime<chrono::Utc>,
    kind: String,
    instruction_id: Option<i64>,
    memo: String,
    currency: String,
    amount_minor: i64,
    balance_after_minor: i64,
}

#[derive(sqlx::FromRow)]
struct Daily {
    days: i64,
    lowest: Option<i64>,
    average: Option<i64>,
    earned: Option<i64>,
}

// The month's bounds, in SQL: the start of its first day and of the day after its last,
// both US Eastern ($2 is the first day, $3 the last). Macros, so each query is one
// string fixed at compile time (`concat!`); every value is a bound parameter.
macro_rules! start {
    () => {
        "($2::date::timestamp AT TIME ZONE 'America/New_York')"
    };
}
macro_rules! end {
    () => {
        "(($3::date + 1)::timestamp AT TIME ZONE 'America/New_York')"
    };
}

const TOTALS_SQL: &str = concat!(
    "SELECT
         COALESCE(sum(l.amount_minor) FILTER (WHERE e.at < ",
    start!(),
    "), 0)::bigint AS opening,
         COALESCE(sum(l.amount_minor), 0)::bigint AS closing,
         COALESCE(sum(l.amount_minor) FILTER (WHERE e.at >= ",
    start!(),
    " AND l.amount_minor > 0), 0)::bigint AS credits,
         COALESCE(-sum(l.amount_minor) FILTER (WHERE e.at >= ",
    start!(),
    " AND l.amount_minor < 0), 0)::bigint AS debits,
         COALESCE(sum(l.amount_minor) FILTER (WHERE e.at >= ",
    start!(),
    " AND e.kind = 'interest'), 0)::bigint AS interest,
         COALESCE(-sum(l.amount_minor) FILTER (WHERE e.at >= ",
    start!(),
    " AND e.kind = 'fee'), 0)::bigint AS fees,
         count(*) FILTER (WHERE e.at >= ",
    start!(),
    ") AS lines
     FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id
     WHERE l.account = $1 AND e.at < ",
    end!()
);

const LINES_SQL: &str = concat!(
    "SELECT l.entry_id, e.at, e.kind, e.instruction_id, e.memo, l.currency, l.amount_minor,
            ($4 + sum(l.amount_minor) OVER (ORDER BY e.at, l.id))::bigint AS balance_after_minor
     FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id
     WHERE l.account = $1 AND e.at >= ",
    start!(),
    " AND e.at < ",
    end!(),
    "
     ORDER BY e.at, l.id
     LIMIT $5"
);

async fn month(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path((id, month)): Path<(i64, String)>,
) -> Result<Json<MonthlyStatement>, AppError> {
    let scope = actor.scope()?;
    let first = parse_month(&month)
        .ok_or_else(|| AppError::BadRequest("a month is written YYYY-MM, as 2026-11".into()))?;
    let mut conn = s.db.acquire().await?;
    let account = accounts::load(&mut conn, AccountFamily::Bank, id, &scope).await?;
    let today = dates::today();
    if first < opened(&account) || first > month_bounds(today).0 {
        // Before it opened, or not begun yet: no such statement.
        return Err(AppError::NotFound);
    }
    let period = period(&mut conn, first, today).await?;
    let r = account.account_ref.as_str();

    // Everything on one snapshot of the ledger, so the totals and lines agree.
    let mut tx = s.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let totals = sqlx::query_as::<_, Totals>(TOTALS_SQL)
        .bind(r)
        .bind(period.first_day)
        .bind(period.last_day)
        .fetch_one(&mut *tx)
        .await?;
    let lines = sqlx::query_as::<_, Line>(LINES_SQL)
        .bind(r)
        .bind(period.first_day)
        .bind(period.last_day)
        .bind(totals.opening)
        .bind(MAX_LINES)
        .fetch_all(&mut *tx)
        .await?;
    let daily = if account.kind == AccountKind::CreditCard {
        None
    } else {
        let d = sqlx::query_as::<_, Daily>(
            "SELECT count(*) AS days, min(balance_minor) AS lowest,
                    round(avg(balance_minor))::bigint AS average,
                    round(sum(accrued))::bigint AS earned
             FROM deposit_accruals
             WHERE account_ref = $1 AND day BETWEEN $2 AND $3",
        )
        .bind(r)
        .bind(period.first_day)
        .bind(period.last_day)
        .fetch_one(&mut *tx)
        .await?;
        match (d.lowest, d.average) {
            (Some(lowest_minor), Some(average_minor)) => Some(DailyBalances {
                days: i32::try_from(d.days).unwrap_or(i32::MAX),
                lowest_minor,
                average_minor,
                interest_earned_minor: d.earned.unwrap_or(0),
            }),
            _ => None,
        }
    };
    tx.commit().await?;

    Ok(Json(MonthlyStatement {
        account,
        period,
        opening_balance_minor: totals.opening,
        closing_balance_minor: totals.closing,
        credits_minor: totals.credits,
        debits_minor: totals.debits,
        interest_paid_minor: totals.interest,
        fees_minor: totals.fees,
        daily,
        truncated: totals.lines > MAX_LINES,
        lines: lines
            .into_iter()
            .map(|l| StatementLine {
                entry_id: l.entry_id,
                at: l.at,
                kind: l.kind,
                instruction_id: l.instruction_id,
                memo: l.memo,
                currency: l.currency,
                amount_minor: l.amount_minor,
                balance_after_minor: l.balance_after_minor,
            })
            .collect(),
    }))
}
