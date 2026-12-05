//! The Bank's own books, for admins (`common::gl`):
//!
//! | Method | Path                          | What                                                  |
//! |--------|-------------------------------|-------------------------------------------------------|
//! | GET    | `/v1/ledger/trial-balance`    | Every GL account's balance, customers' rolled up      |
//! | GET    | `/v1/ledger/lines`            | One GL account's lines, newest first, a page at a time |
//! | GET    | `/v1/ledger/customers`        | The customer deposits or cards behind a rolled-up row |
//!
//! `as_of=YYYY-MM-DD` (a day already over) reads the books at the end of that day, US
//! Eastern, by each entry's `at`; without it, now. Every read is on one snapshot.

use axum::{
    Extension, Json, Router,
    extract::{Query, State, rejection::QueryRejection},
    middleware,
    routing::get,
};
use chrono::NaiveDate;
use common::{
    dates,
    gl::{
        CARDS, CurrencyBalance, CurrencyBlock, CustomerBalance, CustomerBalances, DEPOSITS, GlLine,
        GlLines, MAX_LINES, TrialBalance, TrialRow, valid_gl_account,
    },
};
use serde::Deserialize;
use sqlx::{PgConnection, Postgres, Transaction};

use crate::{
    AppState,
    auth::{self, Actor},
    error::AppError,
};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/ledger/trial-balance", get(trial_balance))
        .route("/v1/ledger/lines", get(lines))
        .route("/v1/ledger/customers", get(customers))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

const DEFAULT_LINES: i64 = 50;

fn query<T>(q: Result<Query<T>, QueryRejection>) -> Result<T, AppError> {
    q.map(|Query(t)| t)
        .map_err(|e| AppError::BadRequest(e.body_text()))
}

/// A day whose end has passed (US Eastern): only those can be read "as of".
fn past_day(day: Option<NaiveDate>, what: &str) -> Result<Option<NaiveDate>, AppError> {
    match day {
        Some(d) if d >= dates::today() => Err(AppError::BadRequest(format!(
            "{what} must be a day that's over (before today)"
        ))),
        d => Ok(d),
    }
}

/// One snapshot for the whole answer.
async fn snapshot(s: &AppState) -> Result<Transaction<'static, Postgres>, AppError> {
    let mut tx = s.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn day_closed(conn: &mut PgConnection, day: NaiveDate) -> Result<bool, AppError> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM deposit_days WHERE day = $1)")
            .bind(day)
            .fetch_one(conn)
            .await?,
    )
}

// The end of day $N (US Eastern) as a timestamp, or none: one fixed string per query
// (`concat!`), every value bound.
macro_rules! end_of {
    ($n:literal) => {
        concat!(
            "(($",
            $n,
            "::date + 1)::timestamp AT TIME ZONE 'America/New_York')"
        )
    };
}
macro_rules! start_of {
    ($n:literal) => {
        concat!(
            "($",
            $n,
            "::date::timestamp AT TIME ZONE 'America/New_York')"
        )
    };
}

#[derive(Deserialize)]
struct AsOf {
    as_of: Option<NaiveDate>,
}

#[derive(sqlx::FromRow)]
struct TrialSql {
    account: String,
    currency: String,
    accounts: i64,
    lines: i64,
    balance: i64,
}

const TRIAL_SQL: &str = concat!(
    // The customers' rows are named as `gl::DEPOSITS` and `gl::CARDS`.
    "SELECT CASE WHEN l.account LIKE 'ACC-%'
                 THEN CASE WHEN b.kind = 'credit_card' THEN 'cards' ELSE 'deposits' END
                 ELSE l.account END AS account,
            l.currency,
            count(DISTINCT l.account) AS accounts,
            count(*) AS lines,
            sum(l.amount_minor)::bigint AS balance
     FROM ledger_lines l
     JOIN ledger_entries e ON e.id = l.entry_id
     LEFT JOIN bank_accounts b ON b.account_ref = l.account
     WHERE $1::date IS NULL OR e.at < ",
    end_of!("1"),
    "
     GROUP BY 1, 2"
);

/// Where a row sits in its block: GL accounts by name, then the customers'.
fn row_order(account: &str) -> (u8, &str) {
    match account {
        DEPOSITS => (1, ""),
        CARDS => (2, ""),
        a => (0, a),
    }
}

async fn trial_balance(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    q: Result<Query<AsOf>, QueryRejection>,
) -> Result<Json<TrialBalance>, AppError> {
    actor.require_admin("see the Bank's books")?;
    let as_of = past_day(query(q)?.as_of, "as_of")?;
    let mut tx = snapshot(&s).await?;
    let rows: Vec<TrialSql> = sqlx::query_as(TRIAL_SQL)
        .bind(as_of)
        .fetch_all(&mut *tx)
        .await?;
    let day_closed = match as_of {
        Some(d) => day_closed(&mut tx, d).await?,
        None => false,
    };
    tx.commit().await?;
    Ok(Json(TrialBalance {
        as_of,
        day_closed,
        currencies: blocks(rows),
    }))
}

fn blocks(rows: Vec<TrialSql>) -> Vec<CurrencyBlock> {
    let mut out: Vec<CurrencyBlock> = Vec::new();
    for r in rows {
        let row = TrialRow {
            account: r.account,
            accounts: r.accounts,
            lines: r.lines,
            balance_minor: r.balance,
        };
        match out.iter_mut().find(|b| b.currency == r.currency) {
            Some(b) => b.rows.push(row),
            None => out.push(CurrencyBlock {
                currency: r.currency,
                rows: vec![row],
                total_minor: 0,
            }),
        }
    }
    for b in &mut out {
        b.rows
            .sort_by(|x, y| row_order(&x.account).cmp(&row_order(&y.account)));
        // Each entry sums to zero per currency, so this is zero unless something's wrong;
        // saturating, so a broken ledger still shows rather than panics.
        b.total_minor = b
            .rows
            .iter()
            .fold(0i64, |t, r| t.saturating_add(r.balance_minor));
    }
    out.sort_by(|a, b| (a.currency != "USD", &a.currency).cmp(&(b.currency != "USD", &b.currency)));
    out
}

#[derive(Deserialize)]
struct LinesParams {
    account: String,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    before: Option<i64>,
    limit: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct LineSql {
    line_id: i64,
    entry_id: i64,
    at: chrono::DateTime<chrono::Utc>,
    kind: String,
    instruction_id: Option<i64>,
    memo: String,
    currency: String,
    amount_minor: i64,
    others: Vec<String>,
}

// $1 account, $2 from, $3 to, $4 before (a line id), $5 limit.
const LINES_SQL: &str = concat!(
    "SELECT l.id AS line_id, e.id AS entry_id, e.at, e.kind, e.instruction_id, e.memo,
            l.currency, l.amount_minor,
            ARRAY(SELECT o.account FROM ledger_lines o
                  WHERE o.entry_id = l.entry_id AND o.id <> l.id ORDER BY o.id) AS others
     FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id
     WHERE l.account = $1
       AND ($2::date IS NULL OR e.at >= ",
    start_of!("2"),
    ")
       AND ($3::date IS NULL OR e.at < ",
    end_of!("3"),
    ")
       AND ($4::bigint IS NULL OR (e.at, l.id) < (
             SELECT e2.at, l2.id FROM ledger_lines l2 JOIN ledger_entries e2 ON e2.id = l2.entry_id
             WHERE l2.id = $4))
     ORDER BY e.at DESC, l.id DESC
     LIMIT $5"
);

const BALANCES_SQL: &str = concat!(
    "SELECT l.currency, sum(l.amount_minor)::bigint AS balance_minor
     FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id
     WHERE l.account = $1 AND ($2::date IS NULL OR e.at < ",
    end_of!("2"),
    ")
     GROUP BY l.currency ORDER BY l.currency <> 'USD', l.currency"
);

#[derive(sqlx::FromRow)]
struct BalanceSql {
    currency: String,
    balance_minor: i64,
}

async fn lines(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    q: Result<Query<LinesParams>, QueryRejection>,
) -> Result<Json<GlLines>, AppError> {
    actor.require_admin("see the Bank's books")?;
    let p = query(q)?;
    if !valid_gl_account(&p.account) {
        return Err(AppError::BadRequest(
            "account must be a GL account, as GL:cash".into(),
        ));
    }
    let limit = p.limit.unwrap_or(DEFAULT_LINES);
    if !(1..=MAX_LINES).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "limit must be between 1 and {MAX_LINES}"
        )));
    }
    if p.before.is_some_and(|b| b < 1) {
        return Err(AppError::BadRequest("before must be a line id".into()));
    }
    if let (Some(f), Some(t)) = (p.from, p.to)
        && f > t
    {
        return Err(AppError::BadRequest("from must not be after to".into()));
    }
    let mut tx = snapshot(&s).await?;
    // One more than asked, to know whether there's another page.
    let mut rows: Vec<LineSql> = sqlx::query_as(LINES_SQL)
        .bind(&p.account)
        .bind(p.from)
        .bind(p.to)
        .bind(p.before)
        .bind(limit.saturating_add(1))
        .fetch_all(&mut *tx)
        .await?;
    let balances: Vec<BalanceSql> = sqlx::query_as(BALANCES_SQL)
        .bind(&p.account)
        .bind(p.to)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let next_before = if more {
        rows.last().map(|r| r.line_id)
    } else {
        None
    };
    Ok(Json(GlLines {
        account: p.account,
        from: p.from,
        to: p.to,
        balances: balances
            .into_iter()
            .map(|b| CurrencyBalance {
                currency: b.currency,
                balance_minor: b.balance_minor,
            })
            .collect(),
        lines: rows
            .into_iter()
            .map(|r| GlLine {
                line_id: r.line_id,
                entry_id: r.entry_id,
                at: r.at,
                kind: r.kind,
                instruction_id: r.instruction_id,
                memo: r.memo,
                currency: r.currency,
                amount_minor: r.amount_minor,
                others: r.others,
            })
            .collect(),
        next_before,
    }))
}

#[derive(Deserialize)]
struct CustomersParams {
    kind: String,
    as_of: Option<NaiveDate>,
}

#[derive(sqlx::FromRow)]
struct CustomerSql {
    id: i64,
    account_ref: String,
    name: String,
    owner: String,
    status: String,
    currency: String,
    balance_minor: i64,
}

// $1 the bank_accounts kind, $2 as of.
const CUSTOMERS_SQL: &str = concat!(
    "SELECT b.id, b.account_ref, b.name, b.owner, b.status, b.currency,
            COALESCE((SELECT sum(l.amount_minor) FROM ledger_lines l
                      JOIN ledger_entries e ON e.id = l.entry_id
                      WHERE l.account = b.account_ref
                        AND ($2::date IS NULL OR e.at < ",
    end_of!("2"),
    ")), 0)::bigint AS balance_minor
     FROM bank_accounts b
     WHERE b.kind = $1 AND ($2::date IS NULL OR b.created_at < ",
    end_of!("2"),
    ")
     ORDER BY abs(COALESCE((SELECT sum(l.amount_minor) FROM ledger_lines l
                            JOIN ledger_entries e ON e.id = l.entry_id
                            WHERE l.account = b.account_ref
                              AND ($2::date IS NULL OR e.at < ",
    end_of!("2"),
    ")), 0)) DESC, b.account_ref"
);

async fn customers(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    q: Result<Query<CustomersParams>, QueryRejection>,
) -> Result<Json<CustomerBalances>, AppError> {
    actor.require_admin("see the Bank's books")?;
    let p = query(q)?;
    let table_kind = match p.kind.as_str() {
        DEPOSITS => "deposit",
        CARDS => "credit_card",
        _ => {
            return Err(AppError::BadRequest(format!(
                "kind must be {DEPOSITS} or {CARDS}"
            )));
        }
    };
    let as_of = past_day(p.as_of, "as_of")?;
    let mut tx = snapshot(&s).await?;
    let rows: Vec<CustomerSql> = sqlx::query_as(CUSTOMERS_SQL)
        .bind(table_kind)
        .bind(as_of)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(CustomerBalances {
        kind: p.kind,
        as_of,
        rows: rows
            .into_iter()
            .map(|r| CustomerBalance {
                id: r.id,
                account_ref: r.account_ref,
                name: r.name,
                owner: r.owner,
                status: r.status,
                currency: r.currency,
                balance_minor: r.balance_minor,
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(account: &str, currency: &str, balance: i64) -> TrialSql {
        TrialSql {
            account: account.into(),
            currency: currency.into(),
            accounts: 1,
            lines: 1,
            balance,
        }
    }

    #[test]
    fn blocks_by_currency_usd_first() {
        let b = blocks(vec![
            r("GL:nostro:gbp", "GBP", -500),
            r(DEPOSITS, "USD", 1_000),
            r("GL:fx-conversion", "GBP", 500),
            r(CARDS, "USD", -200),
            r("GL:cash", "USD", -800),
        ]);
        let got: Vec<_> = b
            .iter()
            .map(|c| {
                (
                    c.currency.as_str(),
                    c.rows
                        .iter()
                        .map(|r| r.account.as_str())
                        .collect::<Vec<_>>(),
                    c.total_minor,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("USD", vec!["GL:cash", DEPOSITS, CARDS], 0),
                ("GBP", vec!["GL:fx-conversion", "GL:nostro:gbp"], 0),
            ]
        );
    }

    #[test]
    fn an_unbalanced_block_shows_it() {
        let b = blocks(vec![r("GL:cash", "USD", -800), r(DEPOSITS, "USD", 700)]);
        assert_eq!(b[0].total_minor, -100);
    }
}
