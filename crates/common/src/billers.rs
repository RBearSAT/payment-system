//! The biller directory: the companies people pay bills to (City Power, a card issuer),
//! shared by everyone. A bill (`BIL-`, see `accounts`) is one person's account with one of
//! them: the biller, the customer's number with it, and a nickname.
//!
//! Every biller has a **mailing address**, and is paid **by check** there until an admin
//! adds its bank details (routing and account number); from then on it's paid **by ACH**.
//! Anyone may add a biller they can't find (name, category and address: paid by check);
//! only admins correct one, give it bank details, merge it into another or retire it.
//!
//! **Only electronic billers are shared.** A biller paid by check is private to whoever
//! added it (and admins, who review it): nobody else finds it, or learns it exists. When
//! an admin gives it bank details it's shared with everyone and belongs to no one. So a
//! biller's `paid_by` also says who sees it: [`PaidBy::Ach`] everyone, [`PaidBy::Check`]
//! only the person who added it.
//!
//! The biller's own account number is sealed, masked and fingerprinted like every other
//! number; only its masked form ever leaves the Broker, and only to admins.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    account_rules, accounts::UsAccountType, bank_identity::BankIdentity, sensitive::Sensitive,
};

/// What kind of company a biller is: for the search results, and so card issuers can be
/// told apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillerCategory {
    Utility,
    CardIssuer,
    Telecom,
    Insurance,
    Loan,
    Government,
    Other,
}

impl BillerCategory {
    pub const ALL: [Self; 7] = [
        Self::Utility,
        Self::CardIssuer,
        Self::Telecom,
        Self::Insurance,
        Self::Loan,
        Self::Government,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Utility => "utility",
            Self::CardIssuer => "card_issuer",
            Self::Telecom => "telecom",
            Self::Insurance => "insurance",
            Self::Loan => "loan",
            Self::Government => "government",
            Self::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Utility => "Utility",
            Self::CardIssuer => "Card issuer",
            Self::Telecom => "Phone and internet",
            Self::Insurance => "Insurance",
            Self::Loan => "Loan or mortgage",
            Self::Government => "Government",
            Self::Other => "Other",
        }
    }
}

/// Whether a biller can still be picked for new bills and paid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillerStatus {
    Active,
    Retired,
}

impl BillerStatus {
    pub const ALL: [Self; 2] = [Self::Active, Self::Retired];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Retired => "retired",
        }
    }
}

/// How a biller is paid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaidBy {
    /// A check mailed to its address: it has no bank details yet.
    Check,
    /// ACH, to its own bank account.
    Ach,
}

impl PaidBy {
    pub const ALL: [Self; 2] = [Self::Check, Self::Ach];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Ach => "ach",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Check => "by check",
            Self::Ach => "electronically (ACH)",
        }
    }
}

string_enum!(BillerCategory, "category");
string_enum!(BillerStatus, "status");
string_enum!(PaidBy, "paid_by");

/// The US states, DC and the territories with ZIP codes: a mailing address's `state`.
pub const US_STATES: [&str; 56] = [
    "AL", "AK", "AZ", "AR", "CA", "CO", "CT", "DE", "DC", "FL", "GA", "HI", "ID", "IL", "IN", "IA",
    "KS", "KY", "LA", "ME", "MD", "MA", "MI", "MN", "MS", "MO", "MT", "NE", "NV", "NH", "NJ", "NM",
    "NY", "NC", "ND", "OH", "OK", "OR", "PA", "RI", "SC", "SD", "TN", "TX", "UT", "VT", "VA", "WA",
    "WV", "WI", "WY", "PR", "GU", "VI", "AS", "MP",
];

/// A US mailing address: where a check is sent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailingAddress {
    pub line1: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub line2: String,
    pub city: String,
    /// Two letters: "CA".
    pub state: String,
    /// "94105" or "94105-1234".
    pub postal_code: String,
}

/// One line of text in an address or a name: spaces collapsed, printable characters
/// only, at most `max` long.
fn clean_line(what: &str, value: &str, max: usize, required: bool) -> Result<String, String> {
    let v = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if v.is_empty() && required {
        return Err(format!("{what} must not be empty"));
    }
    if v.chars().count() > max {
        return Err(format!("{what} must be at most {max} characters"));
    }
    if v.chars().any(char::is_control) {
        return Err(format!("{what} must be plain text"));
    }
    Ok(v)
}

impl MailingAddress {
    /// Trim and check every field. The Broker enforces this; the pages call it too.
    pub fn normalized(self) -> Result<Self, String> {
        let state = self.state.trim().to_ascii_uppercase();
        if !US_STATES.contains(&state.as_str()) {
            return Err("the state must be a US state's two letters, e.g. CA".into());
        }
        let postal_code = self.postal_code.trim().to_string();
        let zip = |s: &str| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit());
        let ok = match postal_code.split_once('-') {
            None => zip(&postal_code),
            Some((five, four)) => {
                zip(five) && four.len() == 4 && four.bytes().all(|b| b.is_ascii_digit())
            }
        };
        if !ok {
            return Err("the ZIP code must be 5 digits, or 5+4 (94105-1234)".into());
        }
        Ok(Self {
            line1: clean_line("the street address", &self.line1, 60, true)?,
            line2: clean_line("the second address line", &self.line2, 60, false)?,
            city: clean_line("the city", &self.city, 40, true)?,
            state,
            postal_code,
        })
    }

    /// "1 Main St, Suite 2, Springfield, IL 62701".
    pub fn one_line(&self) -> String {
        let mut parts = vec![self.line1.as_str()];
        if !self.line2.is_empty() {
            parts.push(&self.line2);
        }
        format!(
            "{}, {}, {} {}",
            parts.join(", "),
            self.city,
            self.state,
            self.postal_code
        )
    }
}

/// A biller's bank details, as admins see them: the number masked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillerBank {
    pub routing_number: String,
    pub account_type: UsAccountType,
    pub number_masked: String,
}

/// A biller in the directory, as the Broker returns it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Biller {
    pub id: i64,
    pub name: String,
    pub category: BillerCategory,
    pub address: MailingAddress,
    pub paid_by: PaidBy,
    pub status: BillerStatus,
    /// Admins only: its bank details, when it has them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank: Option<BillerBank>,
    /// Admins only: who added it, while it's private (paid by check). An electronic
    /// biller belongs to no one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_by: Option<String>,
    /// Admins, private billers only: the shared biller with the same name and ZIP code,
    /// which this one is likely a copy of (merge it in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Biller {
    /// Shared with everyone (it has bank details), rather than private to who added it.
    pub fn is_shared(&self) -> bool {
        self.paid_by == PaidBy::Ach
    }
}

/// Which billers to list (`GET /v1/billers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BillerList<'a> {
    /// Names containing this text (2+ characters): the shared ones and the asker's own.
    Search(&'a str),
    /// The billers the asker added that are still private (waiting for review).
    Mine,
    /// Admins: every private biller, waiting for review, likely copies first.
    Review,
    /// Admins: the whole directory, or only active or retired ones.
    All(Option<BillerStatus>),
}

/// `POST /v1/billers/{id}/merge` (admins): a private biller merged into a shared one. Its
/// bills move to `into` (paid by ACH from then on) and it's retired.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BillerMerge {
    pub into: i64,
}

/// A biller's bank account, given by an admin: ACH goes there.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewBillerBank {
    pub routing_number: String,
    pub account_number: Sensitive,
    pub account_type: UsAccountType,
}

/// Bank details that passed every check.
#[derive(Debug)]
pub struct ValidBillerBank {
    pub routing_number: String,
    pub account_type: UsAccountType,
    /// The full number: sealed before it's stored.
    pub number: Sensitive,
    /// Routing number + account number: its keyed hash spots the same account twice.
    pub identity: Sensitive,
}

impl NewBillerBank {
    pub fn validate(self, bank: &BankIdentity) -> Result<ValidBillerBank, String> {
        let routing_number = account_rules::routing_number(&self.routing_number)?;
        if routing_number == bank.routing_number {
            return Err("a biller's bank can't be this Bank: billers are paid elsewhere".into());
        }
        let number = account_rules::us_account_number(&self.account_number)?;
        let identity = Sensitive::new(format!("biller:{routing_number}:{}", number.expose()));
        Ok(ValidBillerBank {
            routing_number,
            account_type: self.account_type,
            number,
            identity,
        })
    }
}

/// Body of `POST /v1/billers`. Anyone may add one (paid by check); only an admin may
/// include `bank`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewBiller {
    pub name: String,
    pub category: BillerCategory,
    pub address: MailingAddress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank: Option<NewBillerBank>,
}

impl NewBiller {
    /// The name and address, checked and normalized (bank details are checked apart).
    pub fn normalized(self) -> Result<Self, String> {
        Ok(Self {
            name: biller_name(&self.name)?,
            category: self.category,
            address: self.address.normalized()?,
            bank: self.bank,
        })
    }
}

/// A biller's name: 2 to 60 characters of plain text.
pub fn biller_name(name: &str) -> Result<String, String> {
    let name = clean_line("the biller's name", name, 60, true)?;
    if name.chars().count() < 2 {
        return Err("the biller's name must be at least 2 characters".into());
    }
    Ok(name)
}

/// Body of `PATCH /v1/billers/{id}` (admins only): whatever is given changes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BillerChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<BillerCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<MailingAddress>,
    /// New bank details: from the next payment on, its bills are paid by ACH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank: Option<NewBillerBank>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<BillerStatus>,
}

/// The shortest search: two characters.
pub const MIN_QUERY_LEN: usize = 2;
/// The most a search returns.
pub const MAX_RESULTS: i64 = 20;

#[cfg(test)]
mod tests {
    use super::*;

    fn addr() -> MailingAddress {
        MailingAddress {
            line1: "  1  Main St ".into(),
            line2: String::new(),
            city: "Springfield".into(),
            state: "il".into(),
            postal_code: "62701".into(),
        }
    }

    #[test]
    fn addresses_are_normalized_and_checked() {
        let a = addr().normalized().unwrap();
        assert_eq!(a.line1, "1 Main St");
        assert_eq!(a.state, "IL");
        assert_eq!(a.one_line(), "1 Main St, Springfield, IL 62701");
        for bad in [
            MailingAddress {
                state: "XX".into(),
                ..addr()
            },
            MailingAddress {
                postal_code: "6270".into(),
                ..addr()
            },
            MailingAddress {
                postal_code: "62701-12".into(),
                ..addr()
            },
            MailingAddress {
                line1: " ".into(),
                ..addr()
            },
            MailingAddress {
                city: "x".repeat(41),
                ..addr()
            },
            MailingAddress {
                line1: "1 Main\u{7}".into(),
                ..addr()
            },
        ] {
            assert!(bad.clone().normalized().is_err(), "{bad:?}");
        }
        assert!(
            MailingAddress {
                postal_code: "62701-1234".into(),
                ..addr()
            }
            .normalized()
            .is_ok()
        );
    }

    #[test]
    fn bank_details_are_checked_and_never_this_bank() {
        let bank = BankIdentity::default();
        let good = NewBillerBank {
            routing_number: "021000021".into(),
            account_number: Sensitive::new("123 456 789"),
            account_type: UsAccountType::Checking,
        };
        let v = good.clone().validate(&bank).unwrap();
        assert_eq!(v.number.expose(), "123456789");
        assert_eq!(v.identity.expose(), "biller:021000021:123456789");
        let ours = NewBillerBank {
            routing_number: bank.routing_number.clone(),
            ..good.clone()
        };
        assert!(ours.validate(&bank).is_err());
        let bad = NewBillerBank {
            routing_number: "021000022".into(),
            ..good
        };
        assert!(bad.validate(&bank).is_err());
    }

    #[test]
    fn names_and_unknown_fields() {
        assert_eq!(biller_name("  City   Power ").unwrap(), "City Power");
        assert!(biller_name("C").is_err());
        let r: Result<NewBiller, _> = serde_json::from_str(
            r#"{"name": "X Co", "category": "utility", "address": {"line1": "1", "city": "A",
                "state": "CA", "postal_code": "94105"}, "routing_number": "021000021"}"#,
        );
        assert!(r.is_err(), "bank details only inside `bank`");
    }
}
