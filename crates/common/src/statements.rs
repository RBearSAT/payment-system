//! Monthly statements: one per calendar month (US Eastern) for each of the Bank's own
//! accounts, deposits and credit cards alike (the Broker builds them: see
//! `services/broker/src/statements.rs`).
//!
//! A month's statement is **final** once the month is over and the Broker has closed its
//! last day (`deposit_days`), which is when its interest is paid and its fee charged.
//! Until then it is the month to date, and says so.

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::{accounts::Account, ledger::StatementLine};

/// The most lines one month's statement lists; past that it says it was cut short.
pub const MAX_LINES: i64 = 2_000;

/// `GET /v1/bank-accounts/{id}/statements`: the months it has statements for, newest
/// first, from the month it opened to this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatementMonths {
    pub months: Vec<StatementMonth>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatementMonth {
    /// "2026-11".
    pub month: String,
    pub first_day: NaiveDate,
    pub last_day: NaiveDate,
    /// Over, and its last day closed: it won't change.
    pub is_final: bool,
}

/// `GET /v1/bank-accounts/{id}/statements/{YYYY-MM}`: one month's statement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthlyStatement {
    /// The account as it is now (its name, number, product and status).
    pub account: Account,
    pub period: StatementMonth,
    /// The balance at the start of the month's first day (US Eastern).
    pub opening_balance_minor: i64,
    /// At the end of its last day; for the month to date, the balance now.
    pub closing_balance_minor: i64,
    /// Money in, and money out (as a positive number).
    pub credits_minor: i64,
    pub debits_minor: i64,
    /// Interest paid into it, and fees charged, in the month.
    pub interest_paid_minor: i64,
    pub fees_minor: i64,
    /// A deposit's days closed in the month: how many, its lowest and its average
    /// end-of-day balance, and the interest those days earned, rounded to the cent.
    /// None for a card, or before any of the month's days is closed.
    pub daily: Option<DailyBalances>,
    /// The month's lines, oldest first, each with the balance after it.
    pub lines: Vec<StatementLine>,
    /// More than [`MAX_LINES`]: only the first ones are listed (the totals count all).
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyBalances {
    pub days: i32,
    pub lowest_minor: i64,
    pub average_minor: i64,
    pub interest_earned_minor: i64,
}

/// "2026-11" → that month's first day. None unless it's a real month, written so.
pub fn parse_month(s: &str) -> Option<NaiveDate> {
    let (y, m) = s.split_once('-')?;
    if y.len() != 4 || m.len() != 2 || !y.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    NaiveDate::from_ymd_opt(y.parse().ok()?, m.parse().ok()?, 1)
}

/// The month's first and last day.
pub fn month_bounds(first: NaiveDate) -> (NaiveDate, NaiveDate) {
    let first = first.with_day(1).unwrap_or(first);
    let next = first
        .checked_add_months(chrono::Months::new(1))
        .unwrap_or(NaiveDate::MAX);
    (first, next.pred_opt().unwrap_or(first))
}

/// "2026-11".
pub fn month_key(d: NaiveDate) -> String {
    d.format("%Y-%m").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn reads_a_month() {
        assert_eq!(parse_month("2026-11"), Some(d(2026, 11, 1)));
        assert_eq!(parse_month("2026-01"), Some(d(2026, 1, 1)));
        for bad in [
            "2026-13",
            "2026-00",
            "2026-1",
            "26-11",
            "2026/11",
            "2026-11-01",
            "",
            "abcd-ef",
            "+202-11",
        ] {
            assert_eq!(parse_month(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_months_days() {
        assert_eq!(month_bounds(d(2026, 2, 1)), (d(2026, 2, 1), d(2026, 2, 28)));
        assert_eq!(
            month_bounds(d(2028, 2, 14)),
            (d(2028, 2, 1), d(2028, 2, 29))
        );
        assert_eq!(
            month_bounds(d(2026, 12, 5)),
            (d(2026, 12, 1), d(2026, 12, 31))
        );
        assert_eq!(month_key(d(2026, 3, 9)), "2026-03");
    }
}
