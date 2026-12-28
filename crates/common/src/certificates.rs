//! Certificates of deposit (CDs): term deposits. A CD is a deposit on a `certificate`
//! product (see `products`): a term in months, a fixed APY, and an early-close penalty
//! of so many days' interest. The Broker keeps each CD's term
//! (`services/broker/src/certificates.rs`).
//!
//! - **Funded once.** A CD opens with its opening deposit, and its term starts the day
//!   that arrives. It takes no more money in, and it never pays a payment: money leaves
//!   only at maturity or by closing it early.
//! - **Interest** compounds: it's paid into the CD at each month end, like every
//!   deposit's. Its rate is its version's for the whole term.
//! - **At maturity** its owner's choice happens: renew (the default) for another term,
//!   on the product's terms then, or pay out to a deposit of theirs, which closes it.
//!   They're told [`NOTICE_DAYS`] ahead.
//! - **Closing early** pays its balance out less [`penalty`]: so many days' interest,
//!   capped at what it earned this term, so its owner never gets back less than the term
//!   began with. None in the [`GRACE_DAYS`] after a renewal.

use chrono::{Months, NaiveDate};
use serde::{Deserialize, Serialize};

/// How many days before a CD matures its owner is told.
pub const NOTICE_DAYS: u64 = 30;
/// After a renewal, how many days a CD may be closed without a penalty.
pub const GRACE_DAYS: u64 = 10;

/// What happens to a CD when it matures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtMaturity {
    /// Another term, on the product's terms then.
    Renew,
    /// Its balance goes to a deposit its owner chose, and it closes.
    PayOut,
}

impl AtMaturity {
    pub const ALL: [Self; 2] = [Self::Renew, Self::PayOut];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Renew => "renew",
            Self::PayOut => "pay_out",
        }
    }
}

string_enum!(AtMaturity, "maturity choice");

/// A CD's term, as `Account` carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Certificate {
    /// When the current term began: the day its opening deposit arrived, or its last
    /// renewal. None until it's funded.
    pub started_on: Option<NaiveDate>,
    pub matures_on: Option<NaiveDate>,
    /// What it held when the term began, interest earned but not yet posted included.
    pub principal_minor: Option<i64>,
    pub at_maturity: AtMaturity,
    /// For [`AtMaturity::PayOut`]: the deposit it's paid into.
    pub pay_out_to: Option<String>,
    /// After a renewal: it may be closed without a penalty before this day.
    pub grace_ends: Option<NaiveDate>,
}

/// Body of `PUT /v1/bank-accounts/{id}/certificate`: what happens at maturity.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaturityChoice {
    pub at_maturity: AtMaturity,
    /// Required to pay out: one of the owner's own deposits (not a CD).
    #[serde(default)]
    pub pay_out_to: Option<String>,
}

/// Body of `POST /v1/bank-accounts/{id}/certificate/close`: close it now, paying its
/// balance (less any penalty) into `pay_to`, one of the owner's own deposits.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EarlyClose {
    pub pay_to: String,
}

/// `GET /v1/bank-accounts/{id}/certificate`: what closing it now would pay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseQuote {
    /// What's posted to it now.
    pub balance_minor: i64,
    /// Interest earned since the last month end, paid as it closes.
    pub accrued_minor: i64,
    /// Interest earned this term, that included: what the penalty may take.
    pub earned_minor: i64,
    pub penalty_minor: i64,
    /// What its owner would get.
    pub payout_minor: i64,
    /// Why there's no penalty, when there isn't one ("in the grace period", …).
    pub penalty_free: Option<String>,
}

/// When a term begun on `start` ends: `months` later (the month's last day when the day
/// doesn't exist then: Jan 31 + 1 month is Feb 28/29).
pub fn maturity(start: NaiveDate, months: i32) -> Option<NaiveDate> {
    let months = u32::try_from(months).ok().filter(|m| *m > 0)?;
    start.checked_add_months(Months::new(months))
}

/// The early-close penalty: `days` days' simple interest on `balance_minor` at
/// `apy_bps`, to the cent (half up), never more than `earned_minor` (nor less than 0).
pub fn penalty(balance_minor: i64, apy_bps: i32, days: i32, earned_minor: i64) -> i64 {
    if balance_minor <= 0 || apy_bps <= 0 || days <= 0 || earned_minor <= 0 {
        return 0;
    }
    let num = i128::from(balance_minor) * i128::from(apy_bps) * i128::from(days);
    let den: i128 = 10_000 * 365;
    let full = (num + den / 2) / den;
    i64::try_from(full).map_or(earned_minor, |p| p.min(earned_minor))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    #[test]
    fn terms_end_months_later_on_a_day_that_exists() {
        assert_eq!(maturity(d("2026-12-06"), 12), Some(d("2027-12-06")));
        assert_eq!(maturity(d("2027-01-31"), 1), Some(d("2027-02-28")));
        assert_eq!(maturity(d("2027-08-31"), 6), Some(d("2028-02-29")));
        assert_eq!(maturity(d("2026-12-06"), 0), None);
        assert_eq!(maturity(d("2026-12-06"), -3), None);
    }

    #[test]
    fn the_penalty_is_days_of_interest_capped_at_what_was_earned() {
        // 10,000.00 at 3.65% for 90 days: 90.00.
        assert_eq!(penalty(1_000_000, 365, 90, 100_000), 9_000);
        // ...but only 25.00 earned so far: 25.00.
        assert_eq!(penalty(1_000_000, 365, 90, 2_500), 2_500);
        // Half a cent rounds up.
        assert_eq!(penalty(1, 365, 5_000, 100), 1);
        assert_eq!(penalty(1, 365, 4_999, 100), 0);
        // Nothing earned, no rate, no days, nothing held: nothing.
        assert_eq!(penalty(1_000_000, 365, 90, 0), 0);
        assert_eq!(penalty(1_000_000, 0, 90, 5_000), 0);
        assert_eq!(penalty(1_000_000, 365, 0, 5_000), 0);
        assert_eq!(penalty(0, 365, 90, 5_000), 0);
        // The largest terms don't overflow.
        assert_eq!(penalty(i64::MAX, 2_000, 730, 7), 7);
    }

    #[test]
    fn choices_read_and_write_as_snake_case() {
        let c: MaturityChoice =
            serde_json::from_str(r#"{"at_maturity": "pay_out", "pay_out_to": "ACC-00001001"}"#)
                .unwrap();
        assert_eq!(c.at_maturity, AtMaturity::PayOut);
        assert!(
            serde_json::from_str::<MaturityChoice>(r#"{"at_maturity": "renew", "x": 1}"#).is_err()
        );
        assert_eq!("pay_out".parse::<AtMaturity>(), Ok(AtMaturity::PayOut));
    }
}
