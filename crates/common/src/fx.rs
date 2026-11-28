//! Exchange rates and currency conversion, with no floating point.
//!
//! A rate says how many units of the target currency one unit of the source buys
//! (USD → GBP 0.79123456: $1 buys £0.79123456). Rates have at most [`RATE_DP`] decimal
//! places, as `NUMERIC(18,8)` holds them in Postgres. Amounts are whole minor units
//! (cents, pence, yen), and every conversion rounds **half to even** to the result
//! currency's minor unit ([`money::decimals`]: 0 for JPY, 3 for KWD, 2 for most).
//!
//! The Bank sells foreign currency at the correspondent's mid-market rate less a markup
//! ([`customer_rate`]), so a customer always gets a little less than mid-market.

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

use crate::money;

/// Decimal places a rate is kept to.
pub const RATE_DP: u32 = 8;
/// The largest markup: 10%.
pub const MAX_MARGIN_BPS: u32 = 1_000;
/// The markup when `FX_MARGIN_BPS` isn't set: 100 basis points, 1%.
pub const DEFAULT_MARGIN_BPS: u32 = 100;
/// How long a quote holds, in seconds.
pub const QUOTE_SECONDS: i64 = 120;

/// The Bank's flat fee for a payment abroad, in US cents, by how it goes: charged to the
/// payer on top of what the currency costs, shown before they confirm.
pub fn abroad_fee_minor(scheme: crate::accounts::ForeignScheme) -> i64 {
    use crate::accounts::ForeignScheme;
    match scheme {
        ForeignScheme::Wire => 2_500,
        ForeignScheme::Bacs | ForeignScheme::Sepa => 500,
    }
}

/// [`abroad_fee_minor`] for a rail through the correspondent; none for the others.
pub fn rail_fee_minor(rail: crate::instructions::Rail) -> Option<i64> {
    use crate::{accounts::ForeignScheme, instructions::Rail};
    match rail {
        Rail::Wire => Some(abroad_fee_minor(ForeignScheme::Wire)),
        Rail::Bacs => Some(abroad_fee_minor(ForeignScheme::Bacs)),
        Rail::Sepa => Some(abroad_fee_minor(ForeignScheme::Sepa)),
        _ => None,
    }
}

const EVEN: RoundingStrategy = RoundingStrategy::MidpointNearestEven;

/// A new quote id: "Q-" and 32 random hex digits (128 bits), so ids can't be guessed.
pub fn new_quote_id() -> String {
    let (a, b) = (
        getrandom::u64().expect("the OS random number generator"),
        getrandom::u64().expect("the OS random number generator"),
    );
    format!("Q-{a:016x}{b:016x}")
}

/// Whether `id` looks like a quote id.
pub fn is_quote_id(id: &str) -> bool {
    id.len() == 34
        && id.starts_with("Q-")
        && id[2..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Parse a rate ("0.79123456"): positive, at most [`RATE_DP`] places, below 10^10.
pub fn parse_rate(text: &str) -> Result<Decimal, String> {
    let rate: Decimal = text
        .trim()
        .parse()
        .map_err(|_| format!("{text:?} isn't a rate"))?;
    check_rate(rate)?;
    Ok(rate)
}

/// A rate must be positive, with at most [`RATE_DP`] places, and fit `NUMERIC(18,8)`.
pub fn check_rate(rate: Decimal) -> Result<(), String> {
    if rate <= Decimal::ZERO {
        return Err("a rate must be more than 0".into());
    }
    if rate.scale() > RATE_DP && rate.normalize().scale() > RATE_DP {
        return Err(format!("a rate has at most {RATE_DP} decimal places"));
    }
    if rate >= Decimal::from(10_000_000_000_i64) {
        return Err("a rate must be below 10,000,000,000".into());
    }
    Ok(())
}

/// The rate the customer gets: `mid` less `margin_bps` basis points, rounded half-even
/// to [`RATE_DP`] places.
pub fn customer_rate(mid: Decimal, margin_bps: u32) -> Result<Decimal, String> {
    check_rate(mid)?;
    if margin_bps > MAX_MARGIN_BPS {
        return Err(format!(
            "the markup is at most {MAX_MARGIN_BPS} basis points"
        ));
    }
    let keep = Decimal::from(10_000 - margin_bps) / Decimal::from(10_000);
    let rate = (mid * keep).round_dp_with_strategy(RATE_DP, EVEN);
    check_rate(rate)?;
    Ok(rate)
}

/// `amount_minor` of `from`, at `rate` (units of `to` per unit of `from`), in minor units
/// of `to`, rounded half-even. Refuses an amount that rounds to nothing or overflows.
pub fn convert(amount_minor: i64, from: &str, to: &str, rate: Decimal) -> Result<i64, String> {
    check_rate(rate)?;
    let major = Decimal::new(amount_minor, money::decimals(from));
    let result = major
        .checked_mul(rate)
        .ok_or("the amount is too large to convert")?;
    to_minor(result, to)
}

/// How much of `from` buys `target_minor` of `to` at `rate`: the inverse of [`convert`],
/// rounded half-even to `from`'s minor unit.
pub fn source_for(target_minor: i64, from: &str, to: &str, rate: Decimal) -> Result<i64, String> {
    check_rate(rate)?;
    let target = Decimal::new(target_minor, money::decimals(to));
    let source = target
        .checked_div(rate)
        .ok_or("the amount is too large to convert")?;
    to_minor(source, from)
}

/// A major-unit amount in whole minor units of `currency`, rounded half-even.
fn to_minor(amount: Decimal, currency: &str) -> Result<i64, String> {
    let dp = money::decimals(currency);
    let rounded = amount.round_dp_with_strategy(dp, EVEN);
    let minor = rounded
        .checked_mul(Decimal::from(10_i64.pow(dp)))
        .ok_or("the amount is too large to convert")?;
    let minor: i64 = minor
        .trunc()
        .try_into()
        .map_err(|_| "the amount is too large to convert".to_string())?;
    if minor <= 0 {
        return Err(format!("that converts to nothing in {currency}"));
    }
    Ok(minor)
}

/// The correspondent's answer to `GET /rates?base=USD`: mid-market rates, as strings so
/// no float ever touches them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateSheet {
    pub base: String,
    /// Currency → rate ("GBP" → "0.79123456").
    pub rates: std::collections::BTreeMap<String, String>,
    /// Who set them, e.g. "correspondent-mock".
    pub source: String,
    pub as_of: chrono::DateTime<chrono::Utc>,
}

/// Body of `POST /v1/fx/quotes`: pay `creditor_account` (a foreign EXT- account) from
/// `debtor_account` (one of the Bank's own), giving exactly one of the two amounts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewQuote {
    pub debtor_account: String,
    pub creditor_account: String,
    /// What leaves the Bank account, in its currency (USD) minor units.
    #[serde(default)]
    pub send_amount_minor: Option<i64>,
    /// What the payee receives, in their account's currency.
    #[serde(default)]
    pub receive_amount_minor: Option<i64>,
}

/// A quote: both amounts at a rate locked for [`QUOTE_SECONDS`], for one person, once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Quote {
    pub id: String,
    /// How it will be paid: Bacs, SEPA or Wire, all through the correspondent.
    pub rail: crate::instructions::Rail,
    pub debtor_account: String,
    pub creditor_account: String,
    pub source_amount_minor: i64,
    pub source_currency: String,
    /// The Bank's fee, in `source_currency`: the payer pays `source_amount_minor` plus it.
    pub fee_minor: i64,
    pub target_amount_minor: i64,
    pub target_currency: String,
    /// The customer's rate (mid-market less the markup), as a decimal string.
    pub rate: String,
    pub mid_rate: String,
    pub margin_bps: u32,
    pub rate_source: String,
    pub quoted_at: chrono::DateTime<chrono::Utc>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

/// What an instruction paid in another currency carries: the locked quote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FxDetails {
    pub source_amount_minor: i64,
    pub source_currency: String,
    /// The Bank's fee, in `source_currency`, on top of `source_amount_minor` (0 on
    /// payments from before there was one).
    #[serde(default)]
    pub fee_minor: i64,
    pub rate: String,
    pub mid_rate: String,
    pub margin_bps: u32,
    pub quote_id: String,
    pub rate_source: String,
    pub quoted_at: chrono::DateTime<chrono::Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abroad_fees() {
        use crate::instructions::Rail;
        assert_eq!(rail_fee_minor(Rail::Wire), Some(2_500));
        assert_eq!(rail_fee_minor(Rail::Bacs), Some(500));
        assert_eq!(rail_fee_minor(Rail::Sepa), Some(500));
        assert_eq!(rail_fee_minor(Rail::Ach), None);
        assert_eq!(rail_fee_minor(Rail::Book), None);
    }

    fn r(s: &str) -> Decimal {
        parse_rate(s).unwrap()
    }

    #[test]
    fn converts_to_the_target_minor_unit() {
        // $125.50 at 0.79123456 = £99.29993728 → £99.30.
        assert_eq!(convert(12_550, "USD", "GBP", r("0.79123456")), Ok(9_930));
        // JPY has no decimals: $100.00 at 150.123 = ¥15,012.3 → ¥15,012.
        assert_eq!(convert(10_000, "USD", "JPY", r("150.123")), Ok(15_012));
        // KWD has three: $10.00 at 0.30755 = 3.0755 KWD → 3.076 (the tie goes to even 6).
        assert_eq!(convert(1_000, "USD", "KWD", r("0.30755")), Ok(3_076));
        assert_eq!(convert(1_000, "USD", "KWD", r("0.30745")), Ok(3_074));
    }

    #[test]
    fn ties_round_half_to_even() {
        // $1.00 at 0.125 = 0.125 → 0.12 (2 is even); at 0.135 → 0.14; at 0.145 → 0.14.
        assert_eq!(convert(100, "USD", "GBP", r("0.125")), Ok(12));
        assert_eq!(convert(100, "USD", "GBP", r("0.135")), Ok(14));
        assert_eq!(convert(100, "USD", "GBP", r("0.145")), Ok(14));
        // Into yen: $0.01 at 50.5 = ¥0.505 → ¥1; $0.05 at 50 = ¥2.5 → ¥2 (even).
        assert_eq!(convert(1, "USD", "JPY", r("50.5")), Ok(1));
        assert_eq!(convert(5, "USD", "JPY", r("50")), Ok(2));
    }

    #[test]
    fn works_backwards_from_what_is_received() {
        // To receive £100.00 at 0.8: $125.00.
        assert_eq!(source_for(10_000, "USD", "GBP", r("0.8")), Ok(12_500));
        // To receive ¥15,000 at 150.123: $99.918... → $99.92.
        assert_eq!(source_for(15_000, "USD", "JPY", r("150.123")), Ok(9_992));
        // And converting that back lands on (or within a unit of) the amount asked for.
        let usd = source_for(15_000, "USD", "JPY", r("150.123")).unwrap();
        let jpy = convert(usd, "USD", "JPY", r("150.123")).unwrap();
        assert!((jpy - 15_000).abs() <= 1, "{jpy}");
    }

    #[test]
    fn the_markup_comes_off_the_mid_rate() {
        assert_eq!(customer_rate(r("0.8"), 100), Ok(r("0.792")));
        assert_eq!(customer_rate(r("150.123"), 100), Ok(r("148.62177")));
        // Kept to 8 places: 0.12345678 * 0.99 = 0.1222222122 → 0.12222221.
        assert_eq!(customer_rate(r("0.12345678"), 100), Ok(r("0.12222221")));
        assert_eq!(customer_rate(r("0.8"), 0), Ok(r("0.8")));
        assert!(customer_rate(r("0.8"), 1_001).is_err());
    }

    #[test]
    fn quote_ids() {
        let id = new_quote_id();
        assert!(is_quote_id(&id), "{id}");
        assert_ne!(id, new_quote_id());
        assert!(!is_quote_id("Q-123"));
        assert!(!is_quote_id(&id.to_uppercase()));
    }

    #[test]
    fn refuses_bad_rates_and_amounts() {
        for bad in ["0", "-1", "abc", "0.123456789", "10000000000"] {
            assert!(parse_rate(bad).is_err(), "{bad}");
        }
        assert!(parse_rate("0.10000000").is_ok(), "trailing zeros are fine");
        // Rounds to nothing.
        assert!(convert(1, "USD", "JPY", r("0.4")).is_err());
        // Overflow.
        assert!(convert(i64::MAX, "USD", "JPY", r("9999999999")).is_err());
    }
}
