//! The Bank's closed days (`common::deposit_days`) for the React frontend's Days page
//! (`/accounts/days`, admins), under `/accounts/api`:
//!
//! | Method | Path          | What                                                    |
//! |--------|---------------|---------------------------------------------------------|
//! | GET    | `/days`       | The closed days, newest first ([`Days`])                |
//! | POST   | `/days/close` | Close the days that are over and still open → `Done`    |
//!
//! The Broker closes each day by itself shortly after it's over; the button is for when
//! it couldn't (it was down, say). The Broker decides who may see and do this: admins.

use axum::{
    Json, Router,
    extract::{Query, State},
    routing::{get, post},
};
use common::{
    bank_identity::CURRENCY,
    broker::BrokerError,
    deposit_days::{DepositDay, MonthEnd},
    money::format_amount,
    webapi::{ApiError, Done},
    webapp::{AppContext, PageError, capitalize},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/days", get(list))
        .route("/days/close", post(close))
}

/// How many days the page shows unless asked: about two months.
const DEFAULT_DAYS: i64 = 62;
/// The most the Broker lists at once.
const MAX_DAYS: i64 = 366;

/// `GET /accounts/api/days?limit=`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Days {
    /// Newest first.
    pub rows: Vec<DayRow>,
    pub limit: i32,
    pub currency: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct DayRow {
    /// "2026-12-04".
    pub day: String,
    /// "Fri".
    pub weekday: String,
    /// "2026-12-05 00:05 UTC".
    pub closed_at: String,
    /// "the Bank" (by itself) or the admin who asked.
    pub closed_by: String,
    pub deposits: i32,
    /// Interest earned that day, every deposit together: "12.34".
    pub accrued: String,
    /// On a month's last day.
    pub month_end: Option<MonthEndRow>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct MonthEndRow {
    /// "December 2026".
    pub month: String,
    /// "123.45".
    pub interest_paid: String,
    pub interest_paid_to: i32,
    /// "10.00".
    pub fees: String,
    pub fees_charged: i32,
    pub fees_waived: i32,
}

impl MonthEndRow {
    fn new(day: chrono::NaiveDate, m: MonthEnd) -> Self {
        Self {
            month: day.format("%B %Y").to_string(),
            interest_paid: format_amount(m.interest_paid_minor, CURRENCY),
            interest_paid_to: m.interest_paid_to,
            fees: format_amount(m.fees_minor, CURRENCY),
            fees_charged: m.fees_charged,
            fees_waived: m.fees_waived,
        }
    }
}

impl From<DepositDay> for DayRow {
    fn from(d: DepositDay) -> Self {
        Self {
            day: d.day.to_string(),
            weekday: d.day.format("%a").to_string(),
            closed_at: d.closed_at.format("%Y-%m-%d %H:%M UTC").to_string(),
            closed_by: if d.closed_by == common::deposit_days::CLOSED_BY_BROKER {
                "the Bank".into()
            } else {
                d.closed_by
            },
            deposits: d.deposits,
            accrued: format_amount(d.accrued_minor, CURRENCY),
            month_end: d.month_end.map(|m| MonthEndRow::new(d.day, m)),
        }
    }
}

#[derive(Deserialize)]
struct ListQuery {
    limit: Option<i64>,
}

async fn list(
    State(ctx): State<AppContext>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Days>, ApiError> {
    // Bounded here too: the Broker refuses anything outside 1-366.
    let limit = q.limit.unwrap_or(DEFAULT_DAYS).clamp(1, MAX_DAYS);
    let days = ctx.broker.list_deposit_days(limit).await.map_err(refused)?;
    Ok(Json(Days {
        rows: days.into_iter().map(DayRow::from).collect(),
        limit: i32::try_from(limit).unwrap_or(i32::MAX),
        currency: CURRENCY.into(),
    }))
}

async fn close(State(ctx): State<AppContext>) -> Result<Json<Done>, ApiError> {
    let closed = ctx
        .broker
        .close_deposit_days()
        .await
        .map_err(refused)?
        .closed;
    Ok(Json(Done {
        message: closed_message(&closed),
        id: closed.last().map(|d| d.to_string()).unwrap_or_default(),
    }))
}

/// The Broker's refusal (not an admin) in its own words; anything else as usual.
fn refused(e: BrokerError) -> ApiError {
    match e {
        BrokerError::Rejected(msg) => PageError::BadRequest(capitalize(&msg)).into(),
        e => e.into(),
    }
}

fn closed_message(closed: &[chrono::NaiveDate]) -> String {
    match closed {
        [] => "No days were waiting: every day that's over is closed.".into(),
        [d] => format!("Closed {d}."),
        [first, .., last] => format!("Closed {} days, {first} through {last}.", closed.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone, Utc};

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, d).unwrap()
    }

    #[test]
    fn says_what_it_closed() {
        assert!(closed_message(&[]).starts_with("No days were waiting"));
        assert_eq!(closed_message(&[day(3)]), "Closed 2026-11-03.");
        assert_eq!(
            closed_message(&[day(3), day(4), day(5)]),
            "Closed 3 days, 2026-11-03 through 2026-11-05."
        );
    }

    #[test]
    fn a_month_end_row() {
        let row = DayRow::from(DepositDay {
            day: day(30),
            closed_at: Utc.with_ymd_and_hms(2026, 12, 1, 5, 5, 0).unwrap(),
            closed_by: common::deposit_days::CLOSED_BY_BROKER.into(),
            deposits: 3,
            accrued_minor: 1234,
            month_end: Some(MonthEnd {
                interest_paid_minor: 36_000,
                interest_paid_to: 3,
                fees_minor: 500,
                fees_charged: 1,
                fees_waived: 2,
            }),
        });
        assert_eq!(row.day, "2026-11-30");
        assert_eq!(row.weekday, "Mon");
        assert_eq!(row.closed_by, "the Bank");
        assert_eq!(row.closed_at, "2026-12-01 05:05 UTC");
        assert_eq!(row.accrued, "12.34");
        let m = row.month_end.unwrap();
        assert_eq!(m.month, "November 2026");
        assert_eq!(m.interest_paid, "360.00");
        assert_eq!(m.fees, "5.00");
    }
}
