//! Closing the Bank's days: deposit interest and monthly fees (the Broker does it: see
//! `services/broker/src/deposit_days.rs`).
//!
//! Each US Eastern day, once it's over, every deposit's balance at the end of it earns
//! that day's interest: the balance times r / 365, where r is the nominal annual rate
//! that compounds monthly to the product's APY, r = 12 × ((1 + APY)^(1/12) − 1). A
//! balance of zero or less earns nothing. Interest is kept in fractions of a cent and
//! paid, rounded to the cent, on the month's last day. The monthly fee is charged then
//! too, unless the deposit's balance stayed at or above its product's waiver every day
//! of the month (a deposit opened that month pays none). A fee may take a deposit below
//! zero: the overdraft limit is for what the customer spends, not for the Bank's charges.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

/// The Broker's own name in the ledger and audit log when it closes a day by itself.
pub const CLOSED_BY_BROKER: &str = "broker";

/// One closed day, as `GET /v1/deposit-days` lists them (admins), newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepositDay {
    pub day: NaiveDate,
    pub closed_at: DateTime<Utc>,
    /// [`CLOSED_BY_BROKER`], or the admin who asked for the missed days.
    pub closed_by: String,
    /// Deposits not closed at the end of the day.
    pub deposits: i32,
    /// Interest earned that day, every deposit together, rounded to the cent.
    pub accrued_minor: i64,
    /// On a month's last day: what was paid and charged.
    pub month_end: Option<MonthEnd>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonthEnd {
    pub interest_paid_minor: i64,
    /// Deposits paid interest (those that earned at least half a cent).
    pub interest_paid_to: i32,
    pub fees_minor: i64,
    pub fees_charged: i32,
    /// Deposits whose product has a fee, waived by their balance (or opened that month
    /// or with no closed days to judge by).
    pub fees_waived: i32,
}

/// `POST /v1/deposit-days/close` (admins): the days it closed just now, oldest first
/// (empty when none were waiting).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaysClosed {
    pub closed: Vec<NaiveDate>,
}

/// `GET /v1/bank-accounts/{id}/interest`: a deposit's interest earned and not yet paid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccruedInterest {
    /// Rounded to the cent, as it would be paid.
    pub accrued_minor: i64,
    /// The closed days it covers: from `since` through `through` (None: none yet).
    pub since: Option<NaiveDate>,
    pub through: Option<NaiveDate>,
}

/// The nominal annual rate, as a fraction, that compounds monthly to `apy_bps`: what a
/// day's interest is worked out from (÷ 365). For checking the Broker's sums.
pub fn nominal_rate(apy_bps: i32) -> f64 {
    let apy = f64::from(apy_bps) / 10_000.0;
    12.0 * ((1.0 + apy).powf(1.0 / 12.0) - 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nominal_rate_compounds_monthly_to_the_apy() {
        assert_eq!(nominal_rate(0), 0.0);
        for bps in [50, 425, 500, 2000] {
            let r = nominal_rate(bps);
            // Below the APY (compounding adds the rest), and back to it in 12 months.
            assert!(r < f64::from(bps) / 10_000.0);
            let apy = (1.0 + r / 12.0).powi(12) - 1.0;
            assert!(
                (apy - f64::from(bps) / 10_000.0).abs() < 1e-12,
                "{bps}: {apy}"
            );
        }
        // 5.00% APY is about 4.889% nominal.
        assert!((nominal_rate(500) - 0.048_889).abs() < 1e-6);
    }
}
