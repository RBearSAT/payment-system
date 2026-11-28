//! Mid-market rates that wander: each minute every rate moves by up to ±0.2%, unless
//! `MOCK_FX_FIXED=true` holds them where they start.

use std::{collections::BTreeMap, time::Instant};

use chrono::{DateTime, Utc};
use common::fx::{RATE_DP, RateSheet};
use rust_decimal::{Decimal, RoundingStrategy};

/// Where the rates start: units of each currency one US dollar buys.
const START: [(&str, &str); 9] = [
    ("USD", "1"),
    ("GBP", "0.79"),
    ("EUR", "0.92"),
    ("CAD", "1.37"),
    ("MXN", "17.1"),
    ("CHF", "0.88"),
    ("JPY", "150.25"),
    ("AUD", "1.52"),
    // Not offered by the Bank by default; here so three-decimal currencies can be tried.
    ("KWD", "0.3075"),
];
/// The most a rate moves in a minute, in basis points.
const DRIFT_BPS: u64 = 20;
/// Catch up at most an hour of drift in one go.
const MAX_STEPS: u64 = 60;

pub struct Rates {
    /// USD → currency.
    usd: BTreeMap<&'static str, Decimal>,
    fixed: bool,
    last_step: Instant,
}

impl Rates {
    pub fn new(fixed: bool) -> Self {
        Self {
            usd: START
                .iter()
                .map(|(c, r)| (*c, r.parse().expect("a valid starting rate")))
                .collect(),
            fixed,
            last_step: Instant::now(),
        }
    }

    pub fn supports(&self, currency: &str) -> bool {
        self.usd.contains_key(currency)
    }

    /// Every rate from `base`, after letting them drift up to now. `None` for a base it
    /// doesn't quote.
    pub fn sheet(&mut self, base: &str, now: DateTime<Utc>) -> Option<RateSheet> {
        self.drift();
        let base_usd = *self.usd.get(base)?;
        let rates = self
            .usd
            .iter()
            .filter(|(c, _)| **c != base)
            .map(|(c, r)| {
                let cross = (r / base_usd)
                    .round_dp_with_strategy(RATE_DP, RoundingStrategy::MidpointNearestEven)
                    .normalize();
                (c.to_string(), cross.to_string())
            })
            .collect();
        Some(RateSheet {
            base: base.to_string(),
            rates,
            source: if self.fixed {
                "correspondent-mock (fixed)".into()
            } else {
                "correspondent-mock".into()
            },
            as_of: now,
        })
    }

    /// Units of `currency` one US dollar buys now (after letting the rates drift): the
    /// rate it deals at when it pays.
    pub fn usd_to(&mut self, currency: &str) -> Option<Decimal> {
        self.drift();
        self.usd.get(currency).copied()
    }

    fn drift(&mut self) {
        if self.fixed {
            return;
        }
        let minutes = self.last_step.elapsed().as_secs() / 60;
        if minutes == 0 {
            return;
        }
        self.last_step = Instant::now();
        for _ in 0..minutes.min(MAX_STEPS) {
            for (currency, rate) in self.usd.iter_mut() {
                if *currency == "USD" {
                    continue;
                }
                // A whole number of basis points in -DRIFT_BPS..=DRIFT_BPS.
                let bps =
                    (getrandom::u64().unwrap_or(0) % (2 * DRIFT_BPS + 1)) as i64 - DRIFT_BPS as i64;
                let factor = Decimal::ONE + Decimal::new(bps, 4);
                *rate = (*rate * factor)
                    .round_dp_with_strategy(RATE_DP, RoundingStrategy::MidpointNearestEven);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_rates_from_any_base() {
        let mut r = Rates::new(true);
        let usd = r.sheet("USD", Utc::now()).unwrap();
        assert_eq!(usd.rates["GBP"], "0.79");
        assert!(!usd.rates.contains_key("USD"));
        let gbp = r.sheet("GBP", Utc::now()).unwrap();
        // 1 / 0.79 = 1.26582278...
        assert_eq!(gbp.rates["USD"], "1.26582278");
        assert!(r.sheet("XYZ", Utc::now()).is_none());
    }
}
