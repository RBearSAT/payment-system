//! Accounts: shared by the Broker (which stores them) and the Account app (which opens
//! and manages them).
//!
//! An account is a US, UK or EU (SEPA) bank account, or a card. Every app refers to it
//! by its **account reference** (e.g. `ACC-00001001`), which the Broker assigns; payments
//! and transfers use it in their debtor/creditor fields.
//!
//! The account number, IBAN or card number is sensitive. It arrives once, in
//! [`NewAccount`], when the account is opened; the Broker validates and seals it and
//! from then on only ever returns it masked (`XXXXX6789`). Bank codes (routing numbers,
//! sort codes, BICs) are public and returned in full.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    account_rules::{self, CardBrand, format_sort_code},
    instructions::check_currency,
    sensitive::Sensitive,
};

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

/// What kind of account it is. Bank accounts hold one currency each; a card can be
/// charged or paid in any currency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    UsBank,
    UkBank,
    EuBank,
    Card,
}

impl AccountKind {
    pub const ALL: [Self; 4] = [Self::UsBank, Self::UkBank, Self::EuBank, Self::Card];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::UsBank => "us_bank",
            Self::UkBank => "uk_bank",
            Self::EuBank => "eu_bank",
            Self::Card => "card",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::UsBank => "US bank",
            Self::UkBank => "UK bank",
            Self::EuBank => "EU bank (SEPA)",
            Self::Card => "Card",
        }
    }

    /// The one currency a bank account of this kind holds; `None` for cards.
    pub fn fixed_currency(self) -> Option<&'static str> {
        match self {
            Self::UsBank => Some("USD"),
            Self::UkBank => Some("GBP"),
            Self::EuBank => Some("EUR"),
            Self::Card => None,
        }
    }

    /// What the sensitive number is called.
    pub fn number_label(self) -> &'static str {
        match self {
            Self::UsBank | Self::UkBank => "Account number",
            Self::EuBank => "IBAN",
            Self::Card => "Card number",
        }
    }
}

string_enum!(AccountKind, "account kind");

/// A US bank account is a checking or a savings account (ACH needs to know which).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsAccountType {
    Checking,
    Savings,
}

impl UsAccountType {
    pub const ALL: [Self; 2] = [Self::Checking, Self::Savings];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Savings => "savings",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking",
            Self::Savings => "Savings",
        }
    }
}

string_enum!(UsAccountType, "account type");

/// The non-sensitive details of an account, plus its masked number: what the Broker
/// stores in plain columns and returns. Only the fields for the account's kind are set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDetails {
    /// US: 9-digit ABA routing number.
    pub routing_number: Option<String>,
    /// US: the bank the routing number belongs to, from the routing directory (see
    /// [`crate::routing_directory`]). `None` if the directory wasn't loaded when the
    /// account was opened; filled in when it is.
    #[serde(default)]
    pub bank_name: Option<String>,
    /// US: checking or savings.
    pub account_type: Option<UsAccountType>,
    /// UK: 6-digit sort code, without dashes.
    pub sort_code: Option<String>,
    /// EU: the bank's BIC, if given.
    pub bic: Option<String>,
    /// EU: the IBAN's country, e.g. "DE".
    pub country: Option<String>,
    pub card_brand: Option<CardBrand>,
    pub card_exp_month: Option<u8>,
    pub card_exp_year: Option<u16>,
    /// The account number, IBAN or card number with all but the last 4 characters
    /// replaced by X, e.g. "XXXXX6789".
    pub number_masked: String,
}

/// A stored account, as the Broker returns it. It never holds the full number.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: i64,
    /// How every app refers to the account, e.g. "ACC-00001001". Unique; assigned by
    /// the Broker.
    pub account_ref: String,
    /// The account holder, e.g. "Jane Doe".
    pub name: String,
    pub currency: String,
    pub status: AccountStatus,
    pub kind: AccountKind,
    pub details: AccountDetails,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Account {
    /// "US bank · Checking", "Card · Visa · exp 12/2030", "EU bank (SEPA) · DE".
    pub fn kind_label(&self) -> String {
        let d = &self.details;
        let extra = match self.kind {
            AccountKind::UsBank => d.account_type.map(|t| t.label().to_string()),
            AccountKind::UkBank => None,
            AccountKind::EuBank => d.country.clone(),
            AccountKind::Card => d
                .card_brand
                .map(|b| match (d.card_exp_month, d.card_exp_year) {
                    (Some(m), Some(y)) => format!("{} · exp {m:02}/{y}", b.label()),
                    _ => b.label().to_string(),
                }),
        };
        match extra {
            Some(e) => format!("{} · {e}", self.kind.label()),
            None => self.kind.label().to_string(),
        }
    }

    /// The public bank code, in full: routing number, sort code (12-34-56) or BIC.
    pub fn bank_code(&self) -> Option<String> {
        let d = &self.details;
        match self.kind {
            AccountKind::UsBank => d.routing_number.clone(),
            AccountKind::UkBank => d.sort_code.as_deref().map(format_sort_code),
            AccountKind::EuBank => d.bic.clone(),
            AccountKind::Card => None,
        }
    }

    /// The masked number, grouped in fours for cards and IBANs so it's easier to read:
    /// "XXXX XXXX XXXX 1111". Grouping never reveals more characters.
    pub fn number_display(&self) -> String {
        let masked = &self.details.number_masked;
        match self.kind {
            AccountKind::Card | AccountKind::EuBank => group4(masked),
            _ => masked.clone(),
        }
    }

    /// One line for pickers: "ACC-00001001 · Jane Doe · US bank XXXXX6789 · USD".
    pub fn short_label(&self) -> String {
        let card_note = if self.kind == AccountKind::Card {
            " · any currency"
        } else {
            ""
        };
        format!(
            "{} · {} · {} {} · {}{card_note}",
            self.account_ref,
            self.name,
            self.kind.label(),
            self.details.number_masked,
            self.currency,
        )
    }
}

fn group4(s: &str) -> String {
    s.chars()
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Body of `POST /accounts`. New accounts start `active`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewAccount {
    pub name: String,
    /// ISO 4217 code. Bank accounts must hold their kind's currency (it's filled in if
    /// empty); a card's currency is its default. Lowercase is accepted.
    #[serde(default)]
    pub currency: String,
    pub details: NewAccountDetails,
}

/// The kind-specific part of a new account, tagged by `"kind"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NewAccountDetails {
    UsBank {
        routing_number: String,
        account_number: Sensitive,
        account_type: UsAccountType,
    },
    UkBank {
        sort_code: String,
        account_number: Sensitive,
    },
    EuBank {
        iban: Sensitive,
        #[serde(default)]
        bic: String,
    },
    Card {
        card_number: Sensitive,
        exp_month: u8,
        exp_year: u16,
    },
}

impl NewAccountDetails {
    pub fn kind(&self) -> AccountKind {
        match self {
            Self::UsBank { .. } => AccountKind::UsBank,
            Self::UkBank { .. } => AccountKind::UkBank,
            Self::EuBank { .. } => AccountKind::EuBank,
            Self::Card { .. } => AccountKind::Card,
        }
    }
}

/// A new account that passed every check, normalized: what the Broker stores.
/// (`Debug` shows the sensitive fields as `[redacted]`.)
#[derive(Debug)]
pub struct ValidAccount {
    pub name: String,
    pub currency: String,
    pub kind: AccountKind,
    /// Plain details and the masked number.
    pub details: AccountDetails,
    /// The full number, compact (no spaces): sealed before it's stored.
    pub number: Sensitive,
    /// What makes this bank account or card unique, e.g. routing number + account
    /// number. The Broker stores a keyed hash of it, to refuse duplicates.
    pub identity: Sensitive,
}

impl NewAccount {
    /// Normalize and check everything. `today` decides whether a card has expired. The
    /// Broker enforces this on every open; the Account app calls it too, to check its
    /// form before sending it.
    pub fn validate(self, today: NaiveDate) -> Result<ValidAccount, String> {
        // Collapse runs of spaces in names ("Jane   Doe" → "Jane Doe").
        let name = self.name.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() {
            return Err("name must not be empty".into());
        }
        if name.chars().count() > MAX_NAME_LEN {
            return Err(format!("name must be at most {MAX_NAME_LEN} characters"));
        }

        let kind = self.details.kind();
        let mut currency = self.currency.trim().to_ascii_uppercase();
        match kind.fixed_currency() {
            Some(fixed) if currency.is_empty() => currency = fixed.to_string(),
            Some(fixed) if currency != fixed => {
                return Err(format!("{} accounts hold {fixed}", kind.label()));
            }
            _ => check_currency(&currency)?,
        }

        let mut details = AccountDetails::default();
        let (number, identity) = match self.details {
            NewAccountDetails::UsBank {
                routing_number,
                account_number,
                account_type,
            } => {
                let routing = account_rules::routing_number(&routing_number)?;
                let number = account_rules::us_account_number(&account_number)?;
                let identity = format!("us_bank:{routing}:{}", number.expose());
                details.routing_number = Some(routing);
                details.account_type = Some(account_type);
                (number, identity)
            }
            NewAccountDetails::UkBank {
                sort_code,
                account_number,
            } => {
                let sort = account_rules::sort_code(&sort_code)?;
                let number = account_rules::uk_account_number(&account_number)?;
                let identity = format!("uk_bank:{sort}:{}", number.expose());
                details.sort_code = Some(sort);
                (number, identity)
            }
            NewAccountDetails::EuBank { iban, bic } => {
                let (iban, country) = account_rules::iban(&iban)?;
                details.bic = account_rules::bic(&bic)?;
                details.country = Some(country);
                let identity = format!("eu_bank:{}", iban.expose());
                (iban, identity)
            }
            NewAccountDetails::Card {
                card_number,
                exp_month,
                exp_year,
            } => {
                let (pan, brand) = account_rules::card_number(&card_number)?;
                account_rules::card_expiry(exp_month, exp_year, today)?;
                details.card_brand = Some(brand);
                details.card_exp_month = Some(exp_month);
                details.card_exp_year = Some(exp_year);
                let identity = format!("card:{}", pan.expose());
                (pan, identity)
            }
        };
        details.number_masked = number.masked();
        Ok(ValidAccount {
            name,
            currency,
            kind,
            details,
            number,
            identity: Sensitive::new(identity),
        })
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

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 26).unwrap()
    }

    fn us() -> NewAccount {
        NewAccount {
            name: "  Jane   Doe ".into(),
            currency: "".into(),
            details: NewAccountDetails::UsBank {
                routing_number: "021000021".into(),
                account_number: Sensitive::new("1234 5678 9"),
                account_type: UsAccountType::Checking,
            },
        }
    }

    #[test]
    fn validates_a_us_account() {
        let a = us().validate(today()).unwrap();
        assert_eq!(a.name, "Jane Doe");
        assert_eq!(a.currency, "USD", "filled in from the kind");
        assert_eq!(a.kind, AccountKind::UsBank);
        assert_eq!(a.details.routing_number.as_deref(), Some("021000021"));
        assert_eq!(a.details.number_masked, "XXXXX6789");
        assert_eq!(a.number.expose(), "123456789");
        assert_eq!(a.identity.expose(), "us_bank:021000021:123456789");
    }

    #[test]
    fn bank_accounts_hold_their_kind_s_currency() {
        let mut a = us();
        a.currency = "eur".into();
        assert_eq!(
            a.validate(today()).unwrap_err(),
            "US bank accounts hold USD"
        );
        let mut a = us();
        a.currency = "usd".into();
        assert!(a.validate(today()).is_ok());
    }

    #[test]
    fn validates_uk_eu_and_card_accounts() {
        let uk = NewAccount {
            name: "Sam Smith".into(),
            currency: "GBP".into(),
            details: NewAccountDetails::UkBank {
                sort_code: "12-34-56".into(),
                account_number: Sensitive::new("31415926"),
            },
        }
        .validate(today())
        .unwrap();
        assert_eq!(uk.details.sort_code.as_deref(), Some("123456"));
        assert_eq!(uk.details.number_masked, "XXXX5926");

        let eu = NewAccount {
            name: "Max Mustermann".into(),
            currency: String::new(),
            details: NewAccountDetails::EuBank {
                iban: Sensitive::new("DE89 3704 0044 0532 0130 00"),
                bic: "cobadeffxxx".into(),
            },
        }
        .validate(today())
        .unwrap();
        assert_eq!(eu.currency, "EUR");
        assert_eq!(eu.details.country.as_deref(), Some("DE"));
        assert_eq!(eu.details.bic.as_deref(), Some("COBADEFFXXX"));
        assert_eq!(eu.details.number_masked, "XXXXXXXXXXXXXXXXXX3000");

        let card = NewAccount {
            name: "Jane Doe".into(),
            currency: "jpy".into(),
            details: NewAccountDetails::Card {
                card_number: Sensitive::new("4242 4242 4242 4242"),
                exp_month: 12,
                exp_year: 2030,
            },
        }
        .validate(today())
        .unwrap();
        assert_eq!(card.currency, "JPY");
        assert_eq!(card.details.card_brand, Some(CardBrand::Visa));
        assert_eq!(card.details.number_masked, "XXXXXXXXXXXX4242");
    }

    #[test]
    fn rejects_bad_input() {
        let cases: [fn(&mut NewAccount); 4] = [
            |a| a.name = "   ".into(),
            |a| a.name = "A".repeat(MAX_NAME_LEN + 1),
            |a| a.currency = "DOLLARS".into(),
            |a| {
                a.details = NewAccountDetails::UsBank {
                    routing_number: "021000022".into(),
                    account_number: Sensitive::new("123456789"),
                    account_type: UsAccountType::Savings,
                }
            },
        ];
        for (i, break_it) in cases.into_iter().enumerate() {
            let mut a = us();
            break_it(&mut a);
            assert!(a.validate(today()).is_err(), "case {i} should be rejected");
        }
    }

    #[test]
    fn displays() {
        let v = us().validate(today()).unwrap();
        let a = Account {
            id: 1,
            account_ref: "ACC-00001001".into(),
            name: v.name,
            currency: v.currency,
            status: AccountStatus::Active,
            kind: v.kind,
            details: v.details,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        assert_eq!(a.kind_label(), "US bank · Checking");
        assert_eq!(a.bank_code().as_deref(), Some("021000021"));
        assert_eq!(a.number_display(), "XXXXX6789");
        assert_eq!(
            a.short_label(),
            "ACC-00001001 · Jane Doe · US bank XXXXX6789 · USD"
        );
        assert_eq!(group4("XXXXXXXXXXXX1111"), "XXXX XXXX XXXX 1111");
    }

    /// The JSON the Account app sends, for every kind (the Broker decodes exactly this).
    #[test]
    fn decodes_every_kind_from_json() {
        let bodies = [
            r#"{"name":"A","details":{"kind":"us_bank","routing_number":"021000021","account_number":"123456789","account_type":"checking"}}"#,
            r#"{"name":"A","details":{"kind":"uk_bank","sort_code":"12-34-56","account_number":"31415926"}}"#,
            r#"{"name":"Jürgen","details":{"kind":"eu_bank","iban":"DE89 3704 0044 0532 0130 00","bic":"COBADEFFXXX"}}"#,
            r#"{"name":"Café Lumière","details":{"kind":"eu_bank","iban":"FR1420041010050500013M02606"}}"#,
            r#"{"name":"A","details":{"kind":"eu_bank","iban":"FR1420041010050500013M02606"}}"#,
            r#"{"name":"A","currency":"USD","details":{"kind":"card","card_number":"4242424242424242","exp_month":12,"exp_year":2030}}"#,
        ];
        for body in bodies {
            let new: NewAccount =
                serde_json::from_str(body).unwrap_or_else(|e| panic!("{body}: {e}"));
            new.validate(today())
                .unwrap_or_else(|e| panic!("{body}: {e}"));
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
        for k in AccountKind::ALL {
            assert_eq!(k.as_str().parse::<AccountKind>().unwrap(), k);
        }
        for t in UsAccountType::ALL {
            assert_eq!(t.as_str().parse::<UsAccountType>().unwrap(), t);
        }
    }
}
