//! Closing the Bank's days: deposit interest and monthly fees (the rules are in
//! `common::deposit_days`; the tables in the migration `…_deposit_interest.sql`).
//!
//! | Method | Path                              | What                                             |
//! |--------|-----------------------------------|--------------------------------------------------|
//! | GET    | `/v1/deposit-days?limit=`         | The closed days, newest first (admins)           |
//! | POST   | `/v1/deposit-days/close`          | Close the days waiting, now (admins)             |
//! | GET    | `/v1/bank-accounts/{id}/interest` | A deposit's interest earned, not yet paid        |
//!
//! The Broker closes days by itself ([`run`]): every few minutes it closes each US
//! Eastern day that's over and not yet closed, oldest first. The first time, that's only
//! yesterday: no earlier history is made up. Days missed while the Broker was down are
//! closed when it's back. Each day is closed in one transaction, once (its
//! `deposit_days` row), with a lock so two Brokers never close the same day.
//!
//! Closing day D:
//! 1. Every deposit not closed, opened before D ended, gets its balance at the end of D
//!    (its ledger lines dated before then) and that day's interest, kept to 1/10^8 of a
//!    cent: balance × r / 365, r = 12 × ((1 + APY)^(1/12) − 1), worked out in Postgres's
//!    exact NUMERIC arithmetic. Zero or less earns nothing.
//! 2. If D is a month's last day: each deposit's interest for the month, rounded to the
//!    cent (half away from zero), is paid from `GL:interest-expense`; then each
//!    deposit whose product has a monthly fee is charged it to `GL:fee-income`, unless
//!    its balance at the end of every closed day that month was at or above the
//!    product's waiver. One opened that month pays no fee. A deposit closed during the
//!    month isn't paid that month's interest (it had to be emptied to close).
//!    Both are dated at the very end of D, so they're on that month's statement and
//!    count toward the next day's balance.
//! 3. Certificates of deposit (`certificates.rs`): owners of those maturing within 30
//!    days are told, and those maturing on D + 1 renew or pay out, also dated at the end
//!    of D.

use std::time::Duration;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State, rejection::QueryRejection},
    middleware,
    routing::{get, post},
};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use common::{
    accounts::AccountFamily,
    deposit_days::{AccruedInterest, CLOSED_BY_BROKER, DaysClosed, DepositDay, MonthEnd},
    money::format_amount,
};
use serde::Deserialize;
use sqlx::PgConnection;

use crate::{
    AppState, accounts, audit,
    auth::{self, Actor, Caller},
    error::AppError,
    ledger,
};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/deposit-days", get(list))
        .route("/v1/deposit-days/close", post(close_now))
        .route("/v1/bank-accounts/{id}/interest", get(accrued))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

/// How often the Broker looks for days to close, unless DAY_CLOSE_SECONDS says.
pub const DEFAULT_CLOSE_SECONDS: u64 = 300;
/// The most days one look closes (the rest wait for the next).
const MAX_DAYS_AT_ONCE: usize = 400;
const DEFAULT_LIMIT: i64 = 31;
const MAX_LIMIT: i64 = 366;
const USD: &str = "USD";

/// The Broker acting by itself.
fn broker_actor() -> Actor {
    Actor::service(Caller::Settlement, CLOSED_BY_BROKER)
}

/// Close the days waiting, then make idle deposits dormant, every `every`, forever.
pub async fn run(s: AppState, every: Duration) {
    let mut ticks = tokio::time::interval(every);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let today = common::dates::today();
        if let Err(e) = close_waiting(&s, &broker_actor(), today).await {
            tracing::warn!("couldn't close the days waiting: {e}");
        }
        // Then the deposits nobody has used for a year (dormancy.rs).
        if let Err(e) = crate::dormancy::sweep(&s, &broker_actor(), today).await {
            tracing::warn!("couldn't look for dormant deposits: {e}");
        }
        // And notices too old to keep (notices.rs).
        match s.db.acquire().await {
            Ok(mut conn) => {
                if let Err(e) = crate::notices::prune(&mut conn).await {
                    tracing::warn!("couldn't remove old notices: {e}");
                }
            }
            Err(e) => tracing::warn!("couldn't remove old notices: {e}"),
        }
    }
}

/// Close every day that's over and not yet closed, oldest first: from the day after the
/// last one closed (the first time: yesterday) to yesterday. The days it closed.
pub async fn close_waiting(
    s: &AppState,
    actor: &Actor,
    today: NaiveDate,
) -> Result<Vec<NaiveDate>, AppError> {
    let mut closed = Vec::new();
    while closed.len() < MAX_DAYS_AT_ONCE {
        let mut tx = s.db.begin().await?;
        // One closer at a time: a second Broker waits here, then finds the day closed.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('deposit-days', 7))")
            .execute(&mut *tx)
            .await?;
        let last: Option<NaiveDate> = sqlx::query_scalar("SELECT max(day) FROM deposit_days")
            .fetch_one(&mut *tx)
            .await?;
        let next = match last {
            Some(d) => d.succ_opt(),
            None => today.pred_opt(),
        }
        .ok_or_else(|| AppError::Internal("a day out of range".into()))?;
        if next >= today {
            break;
        }
        close_day(&mut tx, actor, next).await?;
        tx.commit().await?;
        closed.push(next);
    }
    Ok(closed)
}

/// When `day` ends: midnight after it, US Eastern (Postgres's time zone rules).
async fn end_of(conn: &mut PgConnection, day: NaiveDate) -> Result<DateTime<Utc>, AppError> {
    Ok(
        sqlx::query_scalar("SELECT (($1::date + 1)::timestamp AT TIME ZONE 'America/New_York')")
            .bind(day)
            .fetch_one(&mut *conn)
            .await?,
    )
}

async fn close_day(conn: &mut PgConnection, actor: &Actor, day: NaiveDate) -> Result<(), AppError> {
    let by = actor.user()?.to_string();
    let ends = end_of(conn, day).await?;
    // 1. Each deposit's balance at the end of the day, and what it earned.
    let (deposits, accrued): (i64, i64) = sqlx::query_as(
        "WITH balances AS (
             SELECT a.account_ref, v.apy_bps,
                    COALESCE((SELECT sum(l.amount_minor)
                              FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id
                              WHERE l.account = a.account_ref AND e.at < $2), 0)::bigint
                        AS balance_minor
             FROM bank_accounts a
             JOIN deposit_product_versions v ON v.id = a.product_version_id
             WHERE a.kind = 'deposit' AND a.status <> 'closed' AND a.created_at < $2
         ),
         earned AS (
             SELECT account_ref, balance_minor, apy_bps,
                    CASE WHEN balance_minor > 0 AND apy_bps > 0
                         THEN round(balance_minor::numeric * 12
                                    * (power(1 + apy_bps / 10000.0, 1.0 / 12) - 1) / 365, 8)
                         ELSE 0 END AS accrued
             FROM balances
         ),
         closed AS (
             INSERT INTO deposit_days (day, closed_by, deposits, accrued)
             SELECT $1, $3, count(*), COALESCE(sum(accrued), 0) FROM earned
             RETURNING day, deposits, accrued
         ),
         rows AS (
             INSERT INTO deposit_accruals (account_ref, day, balance_minor, apy_bps, accrued)
             SELECT e.account_ref, c.day, e.balance_minor, e.apy_bps, e.accrued
             FROM earned e CROSS JOIN closed c
         )
         SELECT deposits::bigint, round(accrued)::bigint FROM closed",
    )
    .bind(day)
    .bind(ends)
    .bind(&by)
    .fetch_one(&mut *conn)
    .await?;

    let mut detail = format!(
        "{deposits} deposit(s), {} USD interest earned",
        format_amount(accrued, USD)
    );
    // 2. The month's last day: pay the interest, charge the fees.
    if day.succ_opt().is_some_and(|next| next.day() == 1) {
        let m = month_end(conn, &by, day, ends).await?;
        detail.push_str(&format!(
            "; month end: {} USD interest paid to {}, {} USD in fees from {} ({} waived)",
            format_amount(m.interest_paid_minor, USD),
            m.interest_paid_to,
            format_amount(m.fees_minor, USD),
            m.fees_charged,
            m.fees_waived
        ));
    }
    // 3. Certificates of deposit maturing.
    let cds = crate::certificates::day_closed(conn, actor, day, ends).await?;
    detail.push_str("; ");
    detail.push_str(&cds);
    audit::record(
        conn,
        actor,
        "deposit.day_closed",
        &format!("day {day}"),
        &detail,
    )
    .await?;
    tracing::info!(%day, closed_by = by, detail, "day closed");
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Fee {
    account_ref: String,
    fee_minor: i64,
    waiver_minor: Option<i64>,
    lowest_minor: Option<i64>,
}

async fn month_end(
    conn: &mut PgConnection,
    by: &str,
    day: NaiveDate,
    ends: DateTime<Utc>,
) -> Result<MonthEnd, AppError> {
    let first = day
        .with_day(1)
        .ok_or_else(|| AppError::Internal("a month without a first day".into()))?;
    let month = day.format("%B %Y").to_string();
    // Its interest: deposits not closed, what they earned this month, to the cent.
    let interest: Vec<(String, i64)> = sqlx::query_as(
        "SELECT x.account_ref, round(sum(x.accrued))::bigint
         FROM deposit_accruals x JOIN bank_accounts a ON a.account_ref = x.account_ref
         WHERE x.day BETWEEN $1 AND $2 AND a.status <> 'closed'
         GROUP BY x.account_ref
         HAVING round(sum(x.accrued)) > 0
         ORDER BY x.account_ref",
    )
    .bind(first)
    .bind(day)
    .fetch_all(&mut *conn)
    .await?;
    // Its fees: deposits on a product with one, opened before the month began, and their
    // lowest end-of-day balance this month.
    let fees: Vec<Fee> = sqlx::query_as(
        "SELECT a.account_ref, v.monthly_fee_minor AS fee_minor,
                v.fee_waiver_balance_minor AS waiver_minor,
                (SELECT min(x.balance_minor) FROM deposit_accruals x
                 WHERE x.account_ref = a.account_ref AND x.day BETWEEN $1 AND $2) AS lowest_minor
         FROM bank_accounts a
         JOIN deposit_product_versions v ON v.id = a.product_version_id
         WHERE a.kind = 'deposit' AND a.status <> 'closed' AND v.monthly_fee_minor > 0
           AND a.created_at < ($1::timestamp AT TIME ZONE 'America/New_York')
         ORDER BY a.account_ref",
    )
    .bind(first)
    .bind(day)
    .fetch_all(&mut *conn)
    .await?;
    let charged: Vec<&Fee> = fees
        .iter()
        .filter(|f| match (f.lowest_minor, f.waiver_minor) {
            // No closed day this month to judge by: nothing charged.
            (None, _) => false,
            (Some(low), Some(waiver)) => low < waiver,
            (Some(_), None) => true,
        })
        .collect();

    // Every account posted to, locked together (in order) before any posting.
    let mut refs: Vec<&str> = interest.iter().map(|(a, _)| a.as_str()).collect();
    refs.extend(charged.iter().map(|f| f.account_ref.as_str()));
    ledger::lock(conn, &refs).await?;
    // Dated at the very end of the day: on this month's statement.
    let at = ends - chrono::Duration::microseconds(1);
    let mut paid = 0i64;
    for (account, minor) in &interest {
        ledger::post_lines_at(
            conn,
            Some(at),
            "interest",
            None,
            by,
            &format!("Interest for {month}"),
            &[
                (account.as_str(), USD, *minor),
                (ledger::GL_INTEREST_EXPENSE, USD, -minor),
            ],
        )
        .await?;
        paid = paid
            .checked_add(*minor)
            .ok_or_else(|| AppError::Internal("interest total out of range".into()))?;
    }
    let mut fee_total = 0i64;
    for f in &charged {
        ledger::post_lines_at(
            conn,
            Some(at),
            "fee",
            None,
            by,
            &format!("Monthly fee for {month}"),
            &[
                (f.account_ref.as_str(), USD, -f.fee_minor),
                (ledger::GL_FEE_INCOME, USD, f.fee_minor),
            ],
        )
        .await?;
        fee_total = fee_total
            .checked_add(f.fee_minor)
            .ok_or_else(|| AppError::Internal("fee total out of range".into()))?;
    }
    let count = |n: usize| i32::try_from(n).map_err(|_| AppError::Internal("too many".into()));
    let m = MonthEnd {
        interest_paid_minor: paid,
        interest_paid_to: count(interest.len())?,
        fees_minor: fee_total,
        fees_charged: count(charged.len())?,
        fees_waived: count(fees.len() - charged.len())?,
    };
    sqlx::query(
        "INSERT INTO deposit_month_ends
             (day, interest_paid_minor, interest_paid_to, fees_minor, fees_charged, fees_waived)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(day)
    .bind(m.interest_paid_minor)
    .bind(m.interest_paid_to)
    .bind(m.fees_minor)
    .bind(m.fees_charged)
    .bind(m.fees_waived)
    .execute(&mut *conn)
    .await?;
    // The month is complete: every account's statement for it is ready (notices.rs).
    crate::notices::statements_ready(conn, &month, ends).await?;
    Ok(m)
}

#[derive(Deserialize)]
struct ListParams {
    limit: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct DayRow {
    day: NaiveDate,
    closed_at: DateTime<Utc>,
    closed_by: String,
    deposits: i32,
    accrued_minor: i64,
    interest_paid_minor: Option<i64>,
    interest_paid_to: Option<i32>,
    fees_minor: Option<i64>,
    fees_charged: Option<i32>,
    fees_waived: Option<i32>,
}

/// The closed days, newest first.
async fn list(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Vec<DepositDay>>, AppError> {
    actor.require_admin("see the closed days")?;
    let Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let rows: Vec<DayRow> = sqlx::query_as(
        "SELECT d.day, d.closed_at, d.closed_by, d.deposits,
                round(d.accrued)::bigint AS accrued_minor,
                m.interest_paid_minor, m.interest_paid_to, m.fees_minor, m.fees_charged,
                m.fees_waived
         FROM deposit_days d LEFT JOIN deposit_month_ends m ON m.day = d.day
         ORDER BY d.day DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(&s.db)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| DepositDay {
                day: r.day,
                closed_at: r.closed_at,
                closed_by: r.closed_by,
                deposits: r.deposits,
                accrued_minor: r.accrued_minor,
                month_end: match (
                    r.interest_paid_minor,
                    r.interest_paid_to,
                    r.fees_minor,
                    r.fees_charged,
                    r.fees_waived,
                ) {
                    (Some(a), Some(b), Some(c), Some(d), Some(e)) => Some(MonthEnd {
                        interest_paid_minor: a,
                        interest_paid_to: b,
                        fees_minor: c,
                        fees_charged: d,
                        fees_waived: e,
                    }),
                    _ => None,
                },
            })
            .collect(),
    ))
}

/// Close the days waiting now, rather than at the next look (admins).
async fn close_now(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<DaysClosed>, AppError> {
    actor.require_admin("close days")?;
    let closed = close_waiting(&s, &actor, common::dates::today()).await?;
    Ok(Json(DaysClosed { closed }))
}

/// A deposit's interest earned since its last payment: the owner's, or anyone's for an
/// admin. Zero (and no days) for anything that isn't a deposit or earns nothing.
async fn accrued(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<AccruedInterest>, AppError> {
    let scope = actor.scope()?;
    let mut conn = s.db.acquire().await?;
    let account = accounts::load(&mut conn, AccountFamily::Bank, id, &scope).await?;
    let (accrued_minor, since, through): (i64, Option<NaiveDate>, Option<NaiveDate>) =
        sqlx::query_as(
            "SELECT COALESCE(round(sum(accrued)), 0)::bigint, min(day), max(day)
             FROM deposit_accruals
             WHERE account_ref = $1
               AND day > COALESCE((SELECT max(day) FROM deposit_month_ends), '-infinity'::date)",
        )
        .bind(&account.account_ref)
        .fetch_one(&mut *conn)
        .await?;
    Ok(Json(AccruedInterest {
        accrued_minor,
        since,
        through,
    }))
}
