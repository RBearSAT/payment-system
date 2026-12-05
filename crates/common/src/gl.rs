//! The Bank's own books, for admins: a trial balance and each GL account's lines (the
//! Broker answers: `services/broker/src/gl.rs`; the Money app's Ledger page draws them).
//!
//! The ledger (`ledger`) keeps one sign for every account: positive is what the Bank
//! owes (a customer's deposit, income), negative what it holds or has spent (cash, a
//! nostro, expenses, what a card holder owes). So a negative balance is a **debit** and a
//! positive one a **credit**, and each currency's balances sum to zero, as each entry does.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

/// Customers' deposits, together, as the trial balance lists them.
pub const DEPOSITS: &str = "deposits";
/// Customers' credit cards, together.
pub const CARDS: &str = "cards";

/// The most lines one page of an account's lines may have.
pub const MAX_LINES: i64 = 200;
/// The longest GL account name taken.
const MAX_ACCOUNT_LEN: usize = 64;

/// `GET /v1/ledger/trial-balance[?as_of=YYYY-MM-DD]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialBalance {
    /// The end of this day (US Eastern); none for now.
    pub as_of: Option<NaiveDate>,
    /// When `as_of` is given: whether the Broker has closed that day (its interest is in).
    pub day_closed: bool,
    /// One block per currency, USD first, then by code.
    pub currencies: Vec<CurrencyBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrencyBlock {
    pub currency: String,
    /// GL accounts by name, then [`DEPOSITS`] and [`CARDS`].
    pub rows: Vec<TrialRow>,
    /// The sum of the rows: zero when the books balance.
    pub total_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialRow {
    /// "GL:cash", or [`DEPOSITS`] / [`CARDS`] for the customers' accounts together.
    pub account: String,
    /// How many accounts the row is (1 for a GL account).
    pub accounts: i64,
    /// How many ledger lines.
    pub lines: i64,
    pub balance_minor: i64,
}

/// `GET /v1/ledger/lines?account=GL:…[&from][&to][&before][&limit]`: a GL account's
/// lines, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlLines {
    pub account: String,
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    /// Its balance in each currency at the end of `to` (or now).
    pub balances: Vec<CurrencyBalance>,
    pub lines: Vec<GlLine>,
    /// Pass as `before` for the next (older) page; none when this is the last.
    pub next_before: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrencyBalance {
    pub currency: String,
    pub balance_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlLine {
    pub line_id: i64,
    pub entry_id: i64,
    pub at: DateTime<Utc>,
    /// The entry's kind: `opening`, `cash_deposit`, `card_charge`, `book`, `settled`,
    /// `interest`, `fee`, ….
    pub kind: String,
    pub instruction_id: Option<i64>,
    pub memo: String,
    pub currency: String,
    pub amount_minor: i64,
    /// The entry's other accounts, in the order posted.
    pub others: Vec<String>,
}

/// `GET /v1/ledger/customers?kind=deposits|cards[&as_of]`: every customer account of
/// that kind with its balance, largest first by size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomerBalances {
    /// [`DEPOSITS`] or [`CARDS`].
    pub kind: String,
    pub as_of: Option<NaiveDate>,
    pub rows: Vec<CustomerBalance>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomerBalance {
    pub id: i64,
    pub account_ref: String,
    pub name: String,
    pub owner: String,
    pub status: String,
    pub currency: String,
    pub balance_minor: i64,
}

/// A GL account's name as the ledger allows it ("GL:" then lower-case letters, colons and
/// dashes), and not too long.
pub fn valid_gl_account(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("GL:") else {
        return false;
    };
    s.len() <= MAX_ACCOUNT_LEN
        && rest.starts_with(|c: char| c.is_ascii_lowercase())
        && rest
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == ':' || c == '-')
}

/// What a GL account is, in words: "Cash", "Clearing: ACH", "Nostro: GBP".
pub fn gl_label(account: &str) -> String {
    let name = account.strip_prefix("GL:").unwrap_or(account);
    match name {
        "cash" => "Cash".into(),
        "opening" => "Opening balances".into(),
        "card-purchases" => "Card purchases".into(),
        "fee-income" => "Fee income".into(),
        "interest-expense" => "Interest expense".into(),
        "fx-conversion" => "FX conversion".into(),
        "fx-gain-loss" => "FX gain and loss".into(),
        DEPOSITS => "Customer deposits".into(),
        CARDS => "Customer credit cards".into(),
        _ => {
            if let Some(rail) = name.strip_prefix("clearing:") {
                format!("Clearing: {}", rail.to_ascii_uppercase())
            } else if let Some(cur) = name.strip_prefix("nostro:") {
                format!("Nostro: {}", cur.to_ascii_uppercase())
            } else {
                name.replace(['-', ':'], " ")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gl_account_names() {
        for ok in [
            "GL:cash",
            "GL:clearing:ach",
            "GL:nostro:gbp",
            "GL:fx-gain-loss",
        ] {
            assert!(valid_gl_account(ok), "{ok}");
        }
        let long = format!("GL:{}", "a".repeat(70));
        for bad in [
            "",
            "GL:",
            "GL:Cash",
            "GL:1",
            "ACC-00000001",
            "gl:cash",
            "GL:cash;",
            "GL: cash",
            &long,
        ] {
            assert!(!valid_gl_account(bad), "{bad}");
        }
    }

    #[test]
    fn labels() {
        assert_eq!(gl_label("GL:cash"), "Cash");
        assert_eq!(gl_label("GL:clearing:ach"), "Clearing: ACH");
        assert_eq!(gl_label("GL:nostro:gbp"), "Nostro: GBP");
        assert_eq!(gl_label(DEPOSITS), "Customer deposits");
        assert_eq!(gl_label("GL:new-thing"), "new thing");
    }
}
