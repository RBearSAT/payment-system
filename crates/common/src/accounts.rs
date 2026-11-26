//! Accounts: shared by the Broker (which stores them) and the Account app (which opens
//! and manages them).
//!
//! The account number is the identifier payments and transfers refer to in their
//! debtor/creditor fields. (The Broker doesn't yet check that those refer to a real
//! account; that's a later step.)

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::instructions::{check_account, check_currency};

/// Longest holder name.
pub const MAX_NAME_LEN: usize = 100;

/// Lifecycle:
///
/// ```text
/// active ⇄ frozen
///   └──────┴──→ closed   (final)
/// ```
///
/// A frozen account is temporarily blocked; a closed one is permanently retired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountStatus {
    Active,
    Frozen,
    Closed,
}

impl AccountStatus {
    pub const ALL: [Self; 3] = [Self::Active, Self::Frozen, Self::Closed];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Frozen => "frozen",
            Self::Closed => "closed",
        }
    }

    /// Whether an account in this state may move to `next`.
    pub fn can_become(self, next: Self) -> bool {
        use AccountStatus::*;
        matches!(
            (self, next),
            (Active, Frozen) | (Frozen, Active) | (Active, Closed) | (Frozen, Closed)
        )
    }

    /// The states an account must be in to move to `next` (used to make the database
    /// update conditional, so the check and the change happen atomically).
    pub fn allowed_from(next: Self) -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|from| from.can_become(next))
            .collect()
    }
}

string_enum!(AccountStatus, "account status");

/// A stored account, as the Broker returns it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: i64,
    /// The identifier used in instructions, e.g. "ACC-1001". Unique.
    pub number: String,
    /// The account holder, e.g. "Jane Doe".
    pub name: String,
    pub currency: String,
    pub status: AccountStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Body of `POST /accounts`. New accounts start `active`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewAccount {
    pub number: String,
    pub name: String,
    /// ISO 4217 code, e.g. "USD". Lowercase is accepted and normalized.
    pub currency: String,
}

impl NewAccount {
    /// Trim and normalize, then check. The Broker enforces this on every create; the
    /// Account app calls it too, to check its form before sending it.
    pub fn normalized(mut self) -> Result<Self, String> {
        self.number = self.number.trim().to_string();
        // Collapse runs of spaces in names ("Jane   Doe" → "Jane Doe").
        self.name = self.name.split_whitespace().collect::<Vec<_>>().join(" ");
        self.currency = self.currency.trim().to_ascii_uppercase();

        check_account("account number", &self.number)?;
        if self.number.chars().any(char::is_whitespace) {
            return Err("account number must not contain spaces".into());
        }
        if self.name.is_empty() {
            return Err("name must not be empty".into());
        }
        if self.name.chars().count() > MAX_NAME_LEN {
            return Err(format!("name must be at most {MAX_NAME_LEN} characters"));
        }
        check_currency(&self.currency)?;
        Ok(self)
    }
}

/// Body of `PATCH /accounts/{id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountStatusChange {
    pub status: AccountStatus,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> NewAccount {
        NewAccount {
            number: " ACC-1001 ".into(),
            name: "  Jane   Doe ".into(),
            currency: "usd".into(),
        }
    }

    #[test]
    fn normalizes_valid_input() {
        let a = valid().normalized().unwrap();
        assert_eq!(a.number, "ACC-1001");
        assert_eq!(a.name, "Jane Doe");
        assert_eq!(a.currency, "USD");
    }

    #[test]
    fn rejects_bad_input() {
        let cases: [fn(&mut NewAccount); 5] = [
            |a| a.number = "  ".into(),
            |a| a.number = "ACC 1001".into(),
            |a| a.number = "A".repeat(65),
            |a| a.name = "   ".into(),
            |a| a.currency = "DOLLARS".into(),
        ];
        for (i, break_it) in cases.into_iter().enumerate() {
            let mut a = valid();
            break_it(&mut a);
            assert!(a.normalized().is_err(), "case {i} should be rejected");
        }
    }

    #[test]
    fn status_transitions() {
        use AccountStatus::*;
        assert!(Active.can_become(Frozen));
        assert!(Frozen.can_become(Active));
        assert!(Active.can_become(Closed));
        assert!(Frozen.can_become(Closed));
        for next in AccountStatus::ALL {
            assert!(!Closed.can_become(next), "closed is final");
        }
        assert!(!Active.can_become(Active));
        assert_eq!(AccountStatus::allowed_from(Closed), vec![Active, Frozen]);
        assert_eq!(AccountStatus::allowed_from(Active), vec![Frozen]);
        assert!(AccountStatus::allowed_from(Frozen) == vec![Active]);
    }

    #[test]
    fn names_round_trip() {
        for s in AccountStatus::ALL {
            assert_eq!(s.as_str().parse::<AccountStatus>().unwrap(), s);
        }
    }
}
