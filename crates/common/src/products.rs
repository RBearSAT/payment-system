//! Deposit products: what the Bank offers its depositors ("Basic Checking", "High-Yield
//! Savings"), each with its terms. The Broker keeps the catalog (see
//! `services/broker/src/products.rs`); every deposit (ACC-) is on one version of one
//! product.
//!
//! **Terms are versioned.** A version can't be changed once written: an admin who changes
//! a product's terms adds a new version. New deposits get the latest version; deposits
//! already open keep theirs until an admin moves them to another, as a bank sends a
//! notice of change. A retired product isn't offered any more, but its deposits keep it.
//!
//! What the terms mean:
//! - `apy_bps`: the annual percentage yield, in basis points (425 = 4.25%).
//! - `monthly_fee_minor`: the monthly maintenance fee, in cents; waived in a month whose
//!   lowest daily balance is at least `fee_waiver_balance_minor`, if that's set.
//! - `min_opening_minor`: what a new deposit must be funded with when it opens.
//! - `overdraft_limit_minor`: how far below zero a checking account may go (0: none).
//! - `monthly_withdrawal_limit`: how many payments out a savings account may make in a
//!   calendar month (absent: no limit).
//!
//! - `term_months`, `penalty_days`: certificates only (and both required for one): how
//!   long a certificate of deposit runs, and how many days' interest closing it early
//!   costs (see `certificates`).
//!
//! Overdrafts are for checking accounts and withdrawal limits for savings: a version that
//! gives one to the other kind is refused. A certificate has a term, a minimum opening
//! deposit of at least 0.01, and no monthly fee, overdraft or withdrawal limit.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::accounts::UsAccountType;

/// Highest APY a product may pay: 20.00%.
pub const MAX_APY_BPS: i32 = 2_000;
/// Highest monthly fee: $100.00.
pub const MAX_MONTHLY_FEE_MINOR: i64 = 10_000;
/// Highest fee-waiver balance or minimum opening deposit: $1,000,000.00 (what one cash
/// deposit may be, so an admin can always fund one).
pub const MAX_BALANCE_TERM_MINOR: i64 = crate::ledger::MAX_POSTING_MINOR;
/// Highest overdraft limit: $10,000.00.
pub const MAX_OVERDRAFT_MINOR: i64 = 1_000_000;
/// Most withdrawals a month a limit may allow.
pub const MAX_MONTHLY_WITHDRAWALS: i32 = 100;
/// Longest product name.
pub const MAX_PRODUCT_NAME_LEN: usize = 60;
/// Longest certificate term: ten years.
pub const MAX_TERM_MONTHS: i32 = 120;
/// Highest early-close penalty: two years' interest.
pub const MAX_PENALTY_DAYS: i32 = 730;

/// What kind of deposit a product is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProductKind {
    Checking,
    Savings,
    /// A certificate of deposit (a term deposit): funded once, for a fixed term at a
    /// fixed rate.
    Certificate,
}

impl ProductKind {
    pub const ALL: [Self; 3] = [Self::Checking, Self::Savings, Self::Certificate];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Savings => "savings",
            Self::Certificate => "certificate",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking",
            Self::Savings => "Savings",
            Self::Certificate => "Certificate of deposit",
        }
    }

    /// The account type its deposits have (what ACH and the bindings know): a
    /// certificate is a savings account.
    pub fn account_type(self) -> UsAccountType {
        match self {
            Self::Checking => UsAccountType::Checking,
            Self::Savings | Self::Certificate => UsAccountType::Savings,
        }
    }
}

string_enum!(ProductKind, "product kind");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductStatus {
    /// Offered for new deposits.
    Active,
    /// Not offered any more; deposits already on it keep it.
    Retired,
}

impl ProductStatus {
    pub const ALL: [Self; 2] = [Self::Active, Self::Retired];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Retired => "retired",
        }
    }
}

string_enum!(ProductStatus, "product status");

/// A version's terms: what's sent to add a product or a version, and part of what's
/// returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductTerms {
    #[serde(default)]
    pub apy_bps: i32,
    #[serde(default)]
    pub monthly_fee_minor: i64,
    /// The fee is waived in a month whose lowest balance is at least this. Only with a fee.
    #[serde(default)]
    pub fee_waiver_balance_minor: Option<i64>,
    #[serde(default)]
    pub min_opening_minor: i64,
    /// Checking only.
    #[serde(default)]
    pub overdraft_limit_minor: i64,
    /// Savings only; absent means no limit.
    #[serde(default)]
    pub monthly_withdrawal_limit: Option<i32>,
    /// Certificates only: how many months a term runs.
    #[serde(default)]
    pub term_months: Option<i32>,
    /// Certificates only: closing one early costs this many days' interest.
    #[serde(default)]
    pub penalty_days: Option<i32>,
}

/// An APY in basis points as a percentage: 425 → "4.25%".
pub fn apy_label(bps: i32) -> String {
    format!("{}.{:02}%", bps / 100, (bps % 100).abs())
}

impl ProductTerms {
    /// The terms in one line, e.g. "4.25% APY · no monthly fee · opens with 100.00 ·
    /// 6 withdrawals a month". Amounts are USD.
    pub fn summary(&self) -> String {
        let usd = |m: i64| crate::money::format_amount(m, "USD");
        if let Some(term) = self.term_months {
            let days = self.penalty_days.unwrap_or(0);
            return [
                format!("{} term", term_label(term)),
                format!("{} APY fixed", apy_label(self.apy_bps)),
                format!("opens with {}", usd(self.min_opening_minor)),
                if days == 0 {
                    "no early-close penalty".to_string()
                } else {
                    format!(
                        "closing early costs {days} day{}' interest",
                        if days == 1 { "" } else { "s" }
                    )
                },
            ]
            .join(" · ");
        }
        let mut parts = vec![format!("{} APY", apy_label(self.apy_bps))];
        parts.push(
            match (self.monthly_fee_minor, self.fee_waiver_balance_minor) {
                (0, _) => "no monthly fee".into(),
                (f, Some(w)) => format!("{} a month, waived from {}", usd(f), usd(w)),
                (f, None) => format!("{} a month", usd(f)),
            },
        );
        if self.min_opening_minor > 0 {
            parts.push(format!("opens with {}", usd(self.min_opening_minor)));
        }
        if self.overdraft_limit_minor > 0 {
            parts.push(format!("overdraft {}", usd(self.overdraft_limit_minor)));
        }
        if let Some(n) = self.monthly_withdrawal_limit {
            parts.push(format!(
                "{n} withdrawal{} a month",
                if n == 1 { "" } else { "s" }
            ));
        }
        parts.join(" · ")
    }

    /// What a product on these terms costs and pays nothing for, and limits nothing: what
    /// the seeded Basic products have.
    pub const NEUTRAL: Self = Self {
        apy_bps: 0,
        monthly_fee_minor: 0,
        fee_waiver_balance_minor: None,
        min_opening_minor: 0,
        overdraft_limit_minor: 0,
        monthly_withdrawal_limit: None,
        term_months: None,
        penalty_days: None,
    };

    /// Check the terms for a product of `kind`.
    pub fn validate(&self, kind: ProductKind) -> Result<(), String> {
        if !(0..=MAX_APY_BPS).contains(&self.apy_bps) {
            return Err("APY must be between 0.00% and 20.00% (apy_bps 0 to 2000)".into());
        }
        if !(0..=MAX_MONTHLY_FEE_MINOR).contains(&self.monthly_fee_minor) {
            return Err("monthly fee must be between 0.00 and 100.00".into());
        }
        match self.fee_waiver_balance_minor {
            Some(_) if self.monthly_fee_minor == 0 => {
                return Err("a fee waiver needs a monthly fee to waive".into());
            }
            Some(b) if !(1..=MAX_BALANCE_TERM_MINOR).contains(&b) => {
                return Err(
                    "fee waiver balance must be more than 0 and at most 1,000,000.00".into(),
                );
            }
            _ => {}
        }
        if !(0..=MAX_BALANCE_TERM_MINOR).contains(&self.min_opening_minor) {
            return Err("minimum opening deposit must be between 0.00 and 1,000,000.00".into());
        }
        if !(0..=MAX_OVERDRAFT_MINOR).contains(&self.overdraft_limit_minor) {
            return Err("overdraft limit must be between 0.00 and 10,000.00".into());
        }
        if self.overdraft_limit_minor > 0 && kind != ProductKind::Checking {
            return Err("only checking products may allow an overdraft".into());
        }
        if let Some(n) = self.monthly_withdrawal_limit {
            if kind != ProductKind::Savings {
                return Err("only savings products may limit withdrawals".into());
            }
            if !(1..=MAX_MONTHLY_WITHDRAWALS).contains(&n) {
                return Err("monthly withdrawal limit must be between 1 and 100".into());
            }
        }
        match (kind, self.term_months, self.penalty_days) {
            (ProductKind::Certificate, Some(term), Some(days)) => {
                if !(1..=MAX_TERM_MONTHS).contains(&term) {
                    return Err(format!(
                        "a certificate's term must be between 1 and {MAX_TERM_MONTHS} months"
                    ));
                }
                if !(0..=MAX_PENALTY_DAYS).contains(&days) {
                    return Err(format!(
                        "the early-close penalty must be between 0 and {MAX_PENALTY_DAYS} days' interest"
                    ));
                }
                if self.monthly_fee_minor != 0 {
                    return Err("a certificate has no monthly fee".into());
                }
                if self.min_opening_minor < 1 {
                    return Err(
                        "a certificate needs a minimum opening deposit of at least 0.01".into(),
                    );
                }
            }
            (ProductKind::Certificate, _, _) => {
                return Err(
                    "a certificate needs a term (term_months) and an early-close penalty \
                     (penalty_days)"
                        .into(),
                );
            }
            (_, None, None) => {}
            _ => return Err("only certificates have a term and an early-close penalty".into()),
        }
        Ok(())
    }
}

/// A term as people say it: "6 months", "1 year", "18 months", "2 years".
pub fn term_label(months: i32) -> String {
    match months {
        12 => "1 year".into(),
        m if m > 12 && m % 12 == 0 => format!("{} years", m / 12),
        1 => "1 month".into(),
        m => format!("{m} months"),
    }
}

/// One version of a product's terms, as written (never changed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductVersion {
    pub id: i64,
    pub product_id: i64,
    /// 1, 2, 3, … within the product.
    pub version: i32,
    #[serde(flatten)]
    pub terms: ProductTerms,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    /// Admins only: how many deposits not yet closed are on this version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_accounts: Option<i64>,
}

/// A product, with its latest version and (for admins) every version, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Product {
    pub id: i64,
    pub name: String,
    pub kind: ProductKind,
    pub status: ProductStatus,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The version new deposits get.
    pub current: ProductVersion,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<ProductVersion>,
}

/// Body of `POST /v1/deposit-products` (admins).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProduct {
    pub name: String,
    pub kind: ProductKind,
    pub terms: ProductTerms,
}

impl NewProduct {
    /// The product's trimmed name, once everything checks out.
    pub fn validate(&self) -> Result<String, String> {
        let name = product_name(&self.name)?;
        self.terms.validate(self.kind)?;
        Ok(name)
    }
}

/// A product name: trimmed, 1 to [`MAX_PRODUCT_NAME_LEN`] characters, no control
/// characters.
pub fn product_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("a product needs a name".into());
    }
    if name.chars().count() > MAX_PRODUCT_NAME_LEN {
        return Err(format!(
            "product name must be at most {MAX_PRODUCT_NAME_LEN} characters"
        ));
    }
    if name.chars().any(char::is_control) {
        return Err("product name can't contain control characters".into());
    }
    Ok(name.to_string())
}

/// Body of `POST /v1/deposit-products/{id}/versions` (admins): new terms for it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProductVersion {
    pub terms: ProductTerms,
}

/// Body of `PATCH /v1/deposit-products/{id}` (admins): retire it, or offer it again.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductStatusChange {
    pub status: ProductStatus,
}

/// Body of `PUT /v1/bank-accounts/{id}/product` (admins): move a deposit to another
/// version, of the same product or another of the same kind.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductMove {
    pub version_id: i64,
}

/// The product a deposit is on, as `Account` carries it, with that version's terms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProduct {
    pub product_id: i64,
    pub name: String,
    pub kind: ProductKind,
    pub version_id: i64,
    pub version: i32,
    #[serde(flatten)]
    pub terms: ProductTerms,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checking(terms: ProductTerms) -> Result<(), String> {
        terms.validate(ProductKind::Checking)
    }

    #[test]
    fn neutral_terms_suit_both_kinds() {
        assert!(checking(ProductTerms::NEUTRAL).is_ok());
        assert!(ProductTerms::NEUTRAL.validate(ProductKind::Savings).is_ok());
    }

    #[test]
    fn ranges_are_checked() {
        let t = ProductTerms::NEUTRAL;
        assert!(
            checking(ProductTerms {
                apy_bps: 2_000,
                ..t
            })
            .is_ok()
        );
        assert!(
            checking(ProductTerms {
                apy_bps: 2_001,
                ..t
            })
            .is_err()
        );
        assert!(checking(ProductTerms { apy_bps: -1, ..t }).is_err());
        assert!(
            checking(ProductTerms {
                monthly_fee_minor: 10_001,
                ..t
            })
            .is_err()
        );
        assert!(
            checking(ProductTerms {
                min_opening_minor: -1,
                ..t
            })
            .is_err()
        );
        assert!(
            checking(ProductTerms {
                min_opening_minor: MAX_BALANCE_TERM_MINOR + 1,
                ..t
            })
            .is_err()
        );
        assert!(
            checking(ProductTerms {
                overdraft_limit_minor: 1_000_001,
                ..t
            })
            .is_err()
        );
    }

    #[test]
    fn a_waiver_needs_a_fee() {
        let t = ProductTerms::NEUTRAL;
        assert!(
            checking(ProductTerms {
                fee_waiver_balance_minor: Some(150_000),
                ..t
            })
            .is_err()
        );
        let fee = ProductTerms {
            monthly_fee_minor: 500,
            ..t
        };
        assert!(
            checking(ProductTerms {
                fee_waiver_balance_minor: Some(150_000),
                ..fee
            })
            .is_ok()
        );
        assert!(
            checking(ProductTerms {
                fee_waiver_balance_minor: Some(0),
                ..fee
            })
            .is_err()
        );
    }

    #[test]
    fn overdraft_is_for_checking_and_limits_for_savings() {
        let t = ProductTerms::NEUTRAL;
        let od = ProductTerms {
            overdraft_limit_minor: 50_000,
            ..t
        };
        assert!(od.validate(ProductKind::Checking).is_ok());
        assert!(od.validate(ProductKind::Savings).is_err());
        let lim = ProductTerms {
            monthly_withdrawal_limit: Some(6),
            ..t
        };
        assert!(lim.validate(ProductKind::Savings).is_ok());
        assert!(lim.validate(ProductKind::Checking).is_err());
        let zero = ProductTerms {
            monthly_withdrawal_limit: Some(0),
            ..t
        };
        assert!(zero.validate(ProductKind::Savings).is_err());
    }

    #[test]
    fn certificates_have_a_term_and_nothing_else() {
        let cd = ProductTerms {
            apy_bps: 450,
            min_opening_minor: 100_000,
            term_months: Some(12),
            penalty_days: Some(90),
            ..ProductTerms::NEUTRAL
        };
        assert!(cd.validate(ProductKind::Certificate).is_ok());
        // Not for the other kinds.
        assert!(cd.validate(ProductKind::Savings).is_err());
        // A term needs a penalty, and both their ranges.
        let no_penalty = ProductTerms {
            penalty_days: None,
            ..cd
        };
        assert!(no_penalty.validate(ProductKind::Certificate).is_err());
        assert!(
            ProductTerms::NEUTRAL
                .validate(ProductKind::Certificate)
                .is_err()
        );
        for bad in [0, 121] {
            let t = ProductTerms {
                term_months: Some(bad),
                ..cd
            };
            assert!(t.validate(ProductKind::Certificate).is_err());
        }
        for bad in [-1, 731] {
            let t = ProductTerms {
                penalty_days: Some(bad),
                ..cd
            };
            assert!(t.validate(ProductKind::Certificate).is_err());
        }
        // No fee, and something to open with.
        let fee = ProductTerms {
            monthly_fee_minor: 500,
            ..cd
        };
        assert!(fee.validate(ProductKind::Certificate).is_err());
        let nothing = ProductTerms {
            min_opening_minor: 0,
            ..cd
        };
        assert!(nothing.validate(ProductKind::Certificate).is_err());
        assert_eq!(
            cd.summary(),
            "1 year term · 4.50% APY fixed · opens with 1,000.00 · closing early costs 90 days' interest"
        );
    }

    #[test]
    fn kinds_and_their_account_types() {
        assert_eq!(
            ProductKind::Certificate.account_type(),
            UsAccountType::Savings
        );
        assert_eq!(
            ProductKind::Checking.account_type(),
            UsAccountType::Checking
        );
        assert_eq!(
            "certificate".parse::<ProductKind>(),
            Ok(ProductKind::Certificate)
        );
        assert_eq!(term_label(6), "6 months");
        assert_eq!(term_label(12), "1 year");
        assert_eq!(term_label(18), "18 months");
        assert_eq!(term_label(24), "2 years");
    }

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(product_name("  Basic Checking ").unwrap(), "Basic Checking");
        assert!(product_name("   ").is_err());
        assert!(product_name(&"x".repeat(61)).is_err());
        assert!(product_name("a\nb").is_err());
    }

    #[test]
    fn terms_default_to_neutral_and_refuse_unknown_fields() {
        let t: ProductTerms = serde_json::from_str("{}").unwrap();
        assert_eq!(t, ProductTerms::NEUTRAL);
        assert!(serde_json::from_str::<ProductTerms>(r#"{"apr_bps": 5}"#).is_err());
    }

    #[test]
    fn a_version_flattens_its_terms() {
        let v = ProductVersion {
            id: 3,
            product_id: 1,
            version: 2,
            terms: ProductTerms {
                apy_bps: 425,
                ..ProductTerms::NEUTRAL
            },
            created_by: "admin".into(),
            created_at: DateTime::<Utc>::from_timestamp(0, 0).unwrap(),
            open_accounts: None,
        };
        let js = serde_json::to_value(&v).unwrap();
        assert_eq!(js["apy_bps"], 425);
        assert!(js.get("terms").is_none());
        assert!(js.get("open_accounts").is_none());
    }
}
