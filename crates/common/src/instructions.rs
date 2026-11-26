//! Payment instructions: the Broker's core record, shared by the Broker (which stores
//! them) and the web apps (which create and display them).
//!
//! Every instruction moves money from a debtor account to a creditor account:
//! - **payment**: paying someone, e.g. a customer paying a merchant.
//! - **transfer**: moving money between two accounts.
//! - **disbursement**: paying money out, e.g. a refund, payroll or loan payout.
//!
//! Amounts are whole numbers of the currency's minor unit (cents for USD), never
//! floating point, so there's no rounding.

use std::{fmt, str::FromStr};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Largest accepted amount in minor units (just under 10 billion units of a
/// two-decimal currency). Guards against typos and overflow.
pub const MAX_AMOUNT_MINOR: i64 = 999_999_999_999;
/// Longest account identifier (generous: an IBAN is at most 34 characters).
pub const MAX_ACCOUNT_LEN: usize = 64;
/// Longest free-text reference (the SEPA remittance-information limit).
pub const MAX_REFERENCE_LEN: usize = 140;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstructionKind {
    Payment,
    Transfer,
    Disbursement,
}

impl InstructionKind {
    pub const ALL: [Self; 3] = [Self::Payment, Self::Transfer, Self::Disbursement];

    /// The lowercase name used in JSON, URLs and the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Payment => "payment",
            Self::Transfer => "transfer",
            Self::Disbursement => "disbursement",
        }
    }
}

/// Lifecycle: every instruction starts `Pending` and moves exactly once to one of
/// the final states. Final instructions never change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstructionStatus {
    Pending,
    Completed,
    Failed,
    Cancelled,
}

impl InstructionStatus {
    pub const ALL: [Self; 4] = [
        Self::Pending,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_final(self) -> bool {
        self != Self::Pending
    }

    /// Whether an instruction in this state may move to `next`.
    pub fn can_become(self, next: Self) -> bool {
        !self.is_final() && next.is_final()
    }
}

/// Generates Display and FromStr from `ALL` and `as_str`, so the names live in one place.
macro_rules! string_enum {
    ($t:ty, $what:literal) => {
        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $t {
            type Err = String;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::ALL
                    .into_iter()
                    .find(|v| v.as_str() == s)
                    .ok_or_else(|| {
                        let names: Vec<_> = Self::ALL.iter().map(|v| v.as_str()).collect();
                        format!(
                            "unknown {} {s:?} (expected one of: {})",
                            $what,
                            names.join(", ")
                        )
                    })
            }
        }
    };
}
string_enum!(InstructionKind, "kind");
string_enum!(InstructionStatus, "status");

/// A stored instruction, as the Broker returns it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instruction {
    pub id: i64,
    pub kind: InstructionKind,
    pub status: InstructionStatus,
    pub amount_minor: i64,
    pub currency: String,
    pub debtor_account: String,
    pub creditor_account: String,
    pub reference: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Body of `POST /instructions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewInstruction {
    pub kind: InstructionKind,
    pub amount_minor: i64,
    /// ISO 4217 code, e.g. "USD". Lowercase is accepted and normalized.
    pub currency: String,
    /// Account the money comes from.
    pub debtor_account: String,
    /// Account the money goes to.
    pub creditor_account: String,
    #[serde(default)]
    pub reference: String,
}

impl NewInstruction {
    /// Trim and normalize the fields, then check them. The Broker enforces this on every
    /// create; the web apps can call it too, to check a form before sending it.
    pub fn normalized(mut self) -> Result<Self, String> {
        self.currency = self.currency.trim().to_ascii_uppercase();
        self.debtor_account = self.debtor_account.trim().to_string();
        self.creditor_account = self.creditor_account.trim().to_string();
        self.reference = self.reference.trim().to_string();

        if self.amount_minor <= 0 {
            return Err("amount must be greater than zero".into());
        }
        if self.amount_minor > MAX_AMOUNT_MINOR {
            return Err(format!(
                "amount must be at most {MAX_AMOUNT_MINOR} (in minor units)"
            ));
        }
        if self.currency.len() != 3 || !self.currency.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err("currency must be a 3-letter ISO 4217 code, e.g. USD".into());
        }
        check_account("debtor_account", &self.debtor_account)?;
        check_account("creditor_account", &self.creditor_account)?;
        if self.debtor_account == self.creditor_account {
            return Err("debtor and creditor accounts must be different".into());
        }
        if self.reference.chars().count() > MAX_REFERENCE_LEN {
            return Err(format!(
                "reference must be at most {MAX_REFERENCE_LEN} characters"
            ));
        }
        Ok(self)
    }
}

fn check_account(field: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if value.chars().count() > MAX_ACCOUNT_LEN {
        return Err(format!(
            "{field} must be at most {MAX_ACCOUNT_LEN} characters"
        ));
    }
    Ok(())
}

/// Body of `PATCH /instructions/{id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusChange {
    pub status: InstructionStatus,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> NewInstruction {
        NewInstruction {
            kind: InstructionKind::Payment,
            amount_minor: 12_550,
            currency: " usd ".into(),
            debtor_account: " ACC-1 ".into(),
            creditor_account: "ACC-2".into(),
            reference: " Invoice 42 ".into(),
        }
    }

    #[test]
    fn normalizes_valid_input() {
        let n = valid().normalized().unwrap();
        assert_eq!(n.currency, "USD");
        assert_eq!(n.debtor_account, "ACC-1");
        assert_eq!(n.reference, "Invoice 42");
    }

    #[test]
    fn rejects_bad_input() {
        let cases: [fn(&mut NewInstruction); 7] = [
            |n| n.amount_minor = 0,
            |n| n.amount_minor = -5,
            |n| n.amount_minor = MAX_AMOUNT_MINOR + 1,
            |n| n.currency = "US".into(),
            |n| n.currency = "U5D".into(),
            |n| n.debtor_account = "   ".into(),
            |n| n.creditor_account = "ACC-1".into(), // same as debtor after trimming
        ];
        for (i, break_it) in cases.into_iter().enumerate() {
            let mut n = valid();
            break_it(&mut n);
            assert!(n.normalized().is_err(), "case {i} should be rejected");
        }
    }

    #[test]
    fn only_pending_moves_and_only_to_a_final_state() {
        use InstructionStatus::*;
        assert!(Pending.can_become(Completed));
        assert!(Pending.can_become(Failed));
        assert!(Pending.can_become(Cancelled));
        assert!(!Pending.can_become(Pending));
        for done in [Completed, Failed, Cancelled] {
            for next in InstructionStatus::ALL {
                assert!(!done.can_become(next), "{done} -> {next} should be refused");
            }
        }
    }

    #[test]
    fn names_round_trip() {
        for k in InstructionKind::ALL {
            assert_eq!(k.as_str().parse::<InstructionKind>().unwrap(), k);
        }
        for s in InstructionStatus::ALL {
            assert_eq!(s.as_str().parse::<InstructionStatus>().unwrap(), s);
        }
        assert!("refund".parse::<InstructionKind>().is_err());
    }
}
