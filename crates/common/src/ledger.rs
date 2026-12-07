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
    /// `opening`, `cash_deposit`, `card_charge`, `book`, `settled`, `interest` or `fee`.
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
            // Made up when the ledger began, so the demo had money to spend.
            ("opening", _) => "Demo opening balance (not real money)".into(),
            ("cash_deposit", _) if self.memo.is_empty() => "Cash deposit".into(),
            ("cash_deposit", _) => format!("Cash deposit: {}", self.memo),
            ("card_charge", _) => format!("Purchase: {}", self.memo),
            // The month's interest or fee (its memo says which month), or a certificate of
            // deposit paid out (its memo says which, and why).
            ("interest" | "fee" | "certificate", _) => self.memo.clone(),
            (_, Some(id)) => format!("Instruction #{id}"),
            (k, None) => k.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: &str, memo: &str, instruction_id: Option<i64>) -> StatementLine {
        StatementLine {
            entry_id: 1,
            at: chrono::Utc::now(),
            kind: kind.into(),
            instruction_id,
            memo: memo.into(),
            currency: "USD".into(),
            amount_minor: 1,
            balance_after_minor: 1,
        }
    }

    #[test]
    fn describes_each_kind() {
        // The opening balances were invented for the demo, and say so.
        assert_eq!(
            line("opening", "opening balance for ACC-00000001", None).describe(),
            "Demo opening balance (not real money)"
        );
        assert_eq!(line("cash_deposit", "", None).describe(), "Cash deposit");
        assert_eq!(
            line("cash_deposit", "till", None).describe(),
            "Cash deposit: till"
        );
        assert_eq!(
            line("card_charge", "Shop", None).describe(),
            "Purchase: Shop"
        );
        assert_eq!(line("settled", "", Some(7)).describe(), "Instruction #7");
        assert_eq!(
            line("interest", "Interest for November 2026", None).describe(),
            "Interest for November 2026"
        );
        assert_eq!(
            line("fee", "Monthly fee for November 2026", None).describe(),
            "Monthly fee for November 2026"
        );
    }
}
