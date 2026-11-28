//! The ledger's requests and answers (the Broker keeps it: see `services/broker/src/ledger.rs`).
//!
//! Amounts are USD minor units (cents). An account's `balance_minor` is what's posted to
//! it: money in a deposit, or (negative) what's owed on a card. A deposit's holds are its
//! payments out not yet final; what it may spend is its balance less those.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The most one cash deposit or card charge may be: $1,000,000.00.
pub const MAX_POSTING_MINOR: i64 = 100_000_000;

/// `POST /v1/bank-accounts/{id}/deposits` (admins): cash paid into a deposit.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CashDeposit {
    pub amount_minor: i64,
    /// Up to 100 characters, e.g. "branch deposit".
    #[serde(default)]
    pub memo: String,
}

/// `POST /v1/bank-accounts/{id}/charges` (admins): a purchase on a card.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CardCharge {
    pub amount_minor: i64,
    /// Where it was bought: 1-100 characters.
    pub merchant: String,
}

/// One line of `GET /v1/bank-accounts/{id}/ledger`, newest first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatementLine {
    pub entry_id: i64,
    pub at: DateTime<Utc>,
    /// `opening`, `cash_deposit`, `card_charge`, `book` or `settled`.
    pub kind: String,
    /// The instruction that moved the money, for `book` and `settled`.
    pub instruction_id: Option<i64>,
    pub memo: String,
    pub currency: String,
    /// In (positive) or out (negative).
    pub amount_minor: i64,
    /// The account's balance once this line was posted.
    pub balance_after_minor: i64,
}

impl StatementLine {
    /// What moved the money, in words.
    pub fn describe(&self) -> String {
        match (self.kind.as_str(), self.instruction_id) {
            ("opening", _) => "Opening balance".into(),
            ("cash_deposit", _) if self.memo.is_empty() => "Cash deposit".into(),
            ("cash_deposit", _) => format!("Cash deposit: {}", self.memo),
            ("card_charge", _) => format!("Purchase: {}", self.memo),
            (_, Some(id)) => format!("Instruction #{id}"),
            (k, None) => k.to_string(),
        }
    }
}
