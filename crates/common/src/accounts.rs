//! Accounts: shared by the Broker (which stores them) and the components that open and
//! manage them.
//!
//! Accounts come in three **families**, each with its own reference prefix, Broker
//! table and endpoint:
//!
//! | Prefix | Family | Managed at | Kinds |
//! |--------|--------|------------|-------|
//! | `ACC-` | this Bank's own accounts | Account Management | deposit (checking or savings), credit card |
//! | `EXT-` | external funding accounts | Money → External accounts | US bank, foreign bank (UK, EU, other), card |
//! | `BIL-` | billing accounts | Money → External accounts | a biller, paid through a linked EXT- US bank account |
//!
//! Every component refers to an account by its **reference** (`ACC-00001001`), which the
//! Broker assigns. One sequence numbers all three families, so a number is never reused
//! under another prefix.
//!
//! Account numbers, IBANs, card numbers and a customer's number with a biller are
//! sensitive. The Bank's own numbers are issued by the Broker; the others arrive once,
//! when the account is opened. Either way the Broker seals them, and only ever returns
//! them masked (`XXXXX6789`). Bank codes (routing numbers, sort codes, BICs) are public
//! and returned in full.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    account_rules::{self, CardBrand, format_sort_code},
    bank_identity::{self, BankIdentity},
    instructions::check_currency,
    sensitive::Sensitive,
};

/// Longest holder or biller name.
pub const MAX_NAME_LEN: usize = 100;
/// Currencies an account at a bank outside the UK and SEPA may hold (paid by wire).
pub const WIRE_CURRENCIES: [&str; 5] = ["CAD", "MXN", "CHF", "JPY", "AUD"];
/// Largest credit limit, in cents ($10 million).
pub const MAX_CREDIT_LIMIT_MINOR: i64 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountFamily {
    /// `ACC-`: issued by this Bank.
    Bank,
    /// `EXT-`: held at other banks, or cards issued elsewhere.
    External,
    /// `BIL-`: billers the Bank's customers pay.
    Billing,
}

impl AccountFamily {
    pub const ALL: [Self; 3] = [Self::Bank, Self::External, Self::Billing];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bank => "bank",
            Self::External => "external",
            Self::Billing => "billing",
        }
    }

    pub fn prefix(self) -> &'static str {
        match self {
            Self::Bank => "ACC",
            Self::External => "EXT",
            Self::Billing => "BIL",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bank => "Bank account",
            Self::External => "External account",
            Self::Billing => "Billing account",
        }
    }

    /// Its collection in the Broker's API: `/v1/bank-accounts`.
    pub fn path(self) -> &'static str {
        match self {
            Self::Bank => "bank-accounts",
            Self::External => "external-accounts",
            Self::Billing => "billing-accounts",
        }
    }

    /// The family a reference belongs to, from its prefix.
    pub fn of_ref(account_ref: &str) -> Option<Self> {
        let (prefix, number) = account_ref.split_once('-')?;
        if number.len() < 8 || !number.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Self::ALL.into_iter().find(|f| f.prefix() == prefix)
    }

    /// Its reference for number `n`: `ACC-00001001`.
    pub fn reference(self, n: i64) -> String {
        format!("{}-{n:08}", self.prefix())
    }
}

string_enum!(AccountFamily, "account family");

/// Lifecycle:
///
/// ```text
/// pending_funding ──(its opening deposit arrives)──→ active ⇄ frozen
///                    (idle 12 months) dormant ⇄ ─┘      │
///        └──────────────────────────────┴────────────┴──────┴──→ closed   (final)
/// ```
///
/// A frozen account is temporarily blocked; a closed one is permanently retired. A new
/// deposit whose product asks for an opening deposit is **pending funding** until it has
/// it: it can receive money, but not pay any out. Nobody makes it active by hand: it
/// becomes active when its balance reaches its product's minimum (see `products`).
///
/// A deposit nobody has used for [`DORMANT_AFTER_MONTHS`] becomes **dormant** (the
/// Broker does it, as it closes the days): like pending funding, it can receive money,
/// and earns interest, but pays none out until its owner (or an admin) **reactivates**
/// it, a step of its own rather than a status change ([`AccountStatus::can_become`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    PendingFunding,
    Active,
    /// A deposit idle for [`DORMANT_AFTER_MONTHS`] (only the Broker makes one dormant).
    Dormant,
    Frozen,
    Closed,
}

/// How long a deposit may go unused before it's dormant: nothing the customer started
/// (a payment, a transfer, money in, a cash deposit), only the Bank's interest and fees.
pub const DORMANT_AFTER_MONTHS: u32 = 12;

impl AccountStatus {
    pub const ALL: [Self; 5] = [
        Self::PendingFunding,
        Self::Active,
        Self::Dormant,
        Self::Frozen,
        Self::Closed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PendingFunding => "pending_funding",
            Self::Active => "active",
            Self::Dormant => "dormant",
            Self::Frozen => "frozen",
            Self::Closed => "closed",
        }
    }

    /// Whether someone (an admin) may move an account in this state to `next`. Pending
    /// funding becomes active by itself, never by request; a dormant deposit is made
    /// active by reactivating it, which also counts as its owner using it.
    pub fn can_become(self, next: Self) -> bool {
        use AccountStatus::*;
        matches!(
            (self, next),
            (Active, Frozen)
                | (Frozen, Active)
                | (Active, Closed)
                | (Frozen, Closed)
                | (PendingFunding, Closed)
                | (Dormant, Frozen)
                | (Dormant, Closed)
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

/// What kind of account it is. Each kind belongs to one family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    /// ACC-: a checking or savings account at this Bank, in USD.
    Deposit,
    /// ACC-: a credit card this Bank issued, in USD, with a credit limit.
    CreditCard,
    /// EXT-: an account at another US bank.
    UsBank,
    /// EXT-: an account at a bank abroad: UK (Bacs), EU (SEPA) or elsewhere (wire).
    /// Foreign accounts only receive money.
    ForeignBank,
    /// EXT-: a card issued elsewhere (published test cards only). Takes any currency.
    Card,
    /// BIL-: a biller, paid through a linked EXT- US bank account.
    Biller,
}

impl AccountKind {
    pub const ALL: [Self; 6] = [
        Self::Deposit,
        Self::CreditCard,
        Self::UsBank,
        Self::ForeignBank,
        Self::Card,
        Self::Biller,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deposit => "deposit",
            Self::CreditCard => "credit_card",
            Self::UsBank => "us_bank",
            Self::ForeignBank => "foreign_bank",
            Self::Card => "card",
            Self::Biller => "biller",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Deposit => "Deposit",
            Self::CreditCard => "Credit card",
            Self::UsBank => "US bank",
            Self::ForeignBank => "Foreign bank",
            Self::Card => "Card",
            Self::Biller => "Biller",
        }
    }

    pub fn family(self) -> AccountFamily {
        match self {
            Self::Deposit | Self::CreditCard => AccountFamily::Bank,
            Self::UsBank | Self::ForeignBank | Self::Card => AccountFamily::External,
            Self::Biller => AccountFamily::Billing,
        }
    }

    /// A card, issued here or elsewhere.
    pub fn is_card(self) -> bool {
        matches!(self, Self::CreditCard | Self::Card)
    }

    /// What the sensitive number is called.
    pub fn number_label(self) -> &'static str {
        match self {
            Self::Deposit | Self::UsBank | Self::ForeignBank => "Account number",
            Self::CreditCard | Self::Card => "Card number",
            Self::Biller => "Your account number with the biller",
        }
    }
}

string_enum!(AccountKind, "account kind");

/// How a foreign bank account is paid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForeignScheme {
    /// UK: sort code and account number, in GBP.
    Bacs,
    /// A SEPA country: IBAN (and BIC), in EUR.
    Sepa,
    /// Anywhere else: the bank's BIC and an account number, in a wire currency.
    Wire,
}

impl ForeignScheme {
    pub const ALL: [Self; 3] = [Self::Bacs, Self::Sepa, Self::Wire];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bacs => "bacs",
            Self::Sepa => "sepa",
            Self::Wire => "wire",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bacs => "UK",
            Self::Sepa => "EU (SEPA)",
            Self::Wire => "Wire",
        }
    }
}

string_enum!(ForeignScheme, "foreign scheme");

/// A checking or a savings account (ACH needs to know which).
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
    /// Deposit and US bank: the 9-digit ABA routing number (the Bank's own for deposits).
    pub routing_number: Option<String>,
    /// Deposit and US bank: checking or savings.
    pub account_type: Option<UsAccountType>,
    /// Foreign bank: how it's paid.
    #[serde(default)]
    pub scheme: Option<ForeignScheme>,
    /// UK: 6-digit sort code, without dashes.
    pub sort_code: Option<String>,
    /// SEPA (if given) and wire: the bank's BIC.
    pub bic: Option<String>,
    /// SEPA and wire: the account's country, e.g. "DE".
    pub country: Option<String>,
    pub card_brand: Option<CardBrand>,
    pub card_exp_month: Option<u8>,
    pub card_exp_year: Option<u16>,
    /// Credit card: its limit, in cents.
    #[serde(default)]
    pub credit_limit_minor: Option<i64>,
    /// Bill: its biller in the directory, the biller's name, and how it's paid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub biller_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub biller_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_by: Option<crate::billers::PaidBy>,
    /// The account number, IBAN, card number or customer number with all but the last 4
    /// characters replaced by X, e.g. "XXXXX6789".
    pub number_masked: String,
}

/// A stored account, as the Broker returns it. It never holds the full number.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    /// Its id within its family's table.
    pub id: i64,
    /// How every component refers to the account, e.g. "ACC-00001001". Unique; assigned
    /// by the Broker.
    pub account_ref: String,
    /// The account holder ("Jane Doe") or the biller ("City Power").
    pub name: String,
    pub currency: String,
    pub status: AccountStatus,
    pub kind: AccountKind,
    pub details: AccountDetails,
    /// Who it belongs to: an Identity user name.
    pub owner: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The Bank's own accounts (ACC-) only: what's posted to it in USD cents (see
    /// `ledger`): money in a deposit, or, negative, what's owed on a card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance_minor: Option<i64>,
    /// The Bank's own accounts only: its payments out not yet final.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_minor: Option<i64>,
    /// Deposits only: the product and version it's on (see `products`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product: Option<crate::products::AccountProduct>,
    /// Certificates of deposit only: its term (see `certificates`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<crate::certificates::Certificate>,
}

impl Account {
    /// What a deposit may spend: its balance less its holds, plus its product's overdraft.
    pub fn available_minor(&self) -> Option<i64> {
        let overdraft = self
            .product
            .as_ref()
            .map_or(0, |p| p.terms.overdraft_limit_minor);
        Some(self.balance_minor? - self.held_minor.unwrap_or(0) + overdraft)
    }

    /// A certificate of deposit (a deposit on a certificate product).
    pub fn is_certificate(&self) -> bool {
        self.product
            .as_ref()
            .is_some_and(|p| p.kind == crate::products::ProductKind::Certificate)
    }

    /// What's owed on one of the Bank's cards (never negative).
    pub fn owed_minor(&self) -> Option<i64> {
        (self.kind == AccountKind::CreditCard).then(|| (-self.balance_minor.unwrap_or(0)).max(0))
    }

    pub fn family(&self) -> AccountFamily {
        self.kind.family()
    }

    /// "Deposit · Checking", "Card · Visa · exp 12/2030", "Foreign bank · EU (SEPA) · DE".
    pub fn kind_label(&self) -> String {
        let d = &self.details;
        let card = || {
            d.card_brand
                .map(|b| match (d.card_exp_month, d.card_exp_year) {
                    (Some(m), Some(y)) => format!("{} · exp {m:02}/{y}", b.label()),
                    _ => b.label().to_string(),
                })
        };
        let extra = match self.kind {
            // A certificate of deposit is a savings account to ACH, but says what it is.
            AccountKind::Deposit if self.is_certificate() => Some(
                crate::products::ProductKind::Certificate
                    .label()
                    .to_string(),
            ),
            AccountKind::Deposit | AccountKind::UsBank => {
                d.account_type.map(|t| t.label().to_string())
            }
            AccountKind::CreditCard | AccountKind::Card => card(),
            AccountKind::ForeignBank => d.scheme.map(|s| match (s, &d.country) {
                (ForeignScheme::Bacs, _) | (_, None) => s.label().to_string(),
                (_, Some(c)) => format!("{} · {c}", s.label()),
            }),
            AccountKind::Biller => d.biller_name.as_ref().map(|b| match d.paid_by {
                Some(p) => format!("{b} · paid {}", p.label()),
                None => b.clone(),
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
            AccountKind::Deposit | AccountKind::UsBank => d.routing_number.clone(),
            AccountKind::ForeignBank => match d.scheme {
                Some(ForeignScheme::Bacs) => d.sort_code.as_deref().map(format_sort_code),
                _ => d.bic.clone(),
            },
            AccountKind::CreditCard | AccountKind::Card | AccountKind::Biller => None,
        }
    }

    /// The masked number, grouped in fours for cards and IBANs so it's easier to read:
    /// "XXXX XXXX XXXX 1111". Grouping never reveals more characters.
    pub fn number_display(&self) -> String {
        let masked = &self.details.number_masked;
        let grouped = self.kind.is_card() || self.details.scheme == Some(ForeignScheme::Sepa);
        if grouped {
            group4(masked)
        } else {
            masked.clone()
        }
    }

    /// One line for pickers: "ACC-00001001 · Jane Doe · Deposit XXXXX6789 · USD".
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

/// Collapse runs of spaces ("Jane   Doe" → "Jane Doe"), check the length, and refuse
/// control characters (Postgres can't store a null one, and names go into bank files).
fn clean_name(name: &str) -> Result<String, String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err("name must not be empty".into());
    }
    if name.chars().count() > MAX_NAME_LEN {
        return Err(format!("name must be at most {MAX_NAME_LEN} characters"));
    }
    if name.chars().any(char::is_control) {
        return Err("name can't contain control characters".into());
    }
    Ok(name)
}

// ---- ACC-: the Bank's own accounts ----

/// Body of `POST /v1/bank-accounts`. The Broker issues the number; new accounts start
/// `active`, in USD.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewBankAccount {
    pub name: String,
    pub details: NewBankAccountDetails,
    /// Who it's for: an Identity user name. Only an admin may name someone else; absent
    /// means whoever is signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NewBankAccountDetails {
    /// A deposit on a product (`products`): `product_id`, or the oldest active product of
    /// `account_type` when only that is given. With both, they must agree. Its
    /// `opening_deposit` is needed when the product has a minimum.
    Deposit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_type: Option<UsAccountType>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        product_id: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opening_deposit: Option<OpeningDeposit>,
    },
    CreditCard {
        credit_limit_minor: i64,
    },
}

/// What a new deposit is opened with: cash at the Bank, or money moved from one of the
/// owner's own accounts, by book from an ACC- deposit or by ACH from an EXT- US bank
/// account. Cash is posted as the deposit opens; a transfer is an instruction like any
/// other, and the deposit is pending funding until it's posted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpeningDeposit {
    /// `"cash"`, or the reference of the account the money comes from.
    pub source: String,
    pub amount_minor: i64,
}

impl OpeningDeposit {
    pub const CASH: &str = "cash";

    pub fn is_cash(&self) -> bool {
        self.source == Self::CASH
    }

    /// What can be checked without the database: the amount (at most what one posting
    /// may be) and the source's shape.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=crate::ledger::MAX_POSTING_MINOR).contains(&self.amount_minor) {
            return Err("the opening deposit must be between 0.01 and 1,000,000.00 USD".into());
        }
        let s = self.source.as_str();
        let is_ref = (s.starts_with("ACC-") || s.starts_with("EXT-"))
            && s.len() > 4
            && s[4..].bytes().all(|b| b.is_ascii_digit());
        if !self.is_cash() && !is_ref {
            return Err(
                "the opening deposit comes from \"cash\", or one of the owner's ACC- or EXT- \
                 accounts"
                    .into(),
            );
        }
        Ok(())
    }
}

/// A new Bank account that passed every check.
#[derive(Debug, Clone)]
pub struct ValidBankAccount {
    pub name: String,
    pub details: NewBankAccountDetails,
}

impl ValidBankAccount {
    pub fn kind(&self) -> AccountKind {
        match self.details {
            NewBankAccountDetails::Deposit { .. } => AccountKind::Deposit,
            NewBankAccountDetails::CreditCard { .. } => AccountKind::CreditCard,
        }
    }
}

impl NewBankAccount {
    pub fn validate(self) -> Result<ValidBankAccount, String> {
        let name = clean_name(&self.name)?;
        if let NewBankAccountDetails::Deposit {
            account_type,
            product_id,
            opening_deposit,
        } = &self.details
        {
            if account_type.is_none() && product_id.is_none() {
                return Err("a deposit needs a product_id (or an account_type)".into());
            }
            if let Some(d) = opening_deposit {
                d.validate()?;
            }
        }
        if let NewBankAccountDetails::CreditCard { credit_limit_minor } = self.details
            && !(1..=MAX_CREDIT_LIMIT_MINOR).contains(&credit_limit_minor)
        {
            return Err("credit limit must be more than 0 and at most 10,000,000.00".into());
        }
        Ok(ValidBankAccount {
            name,
            details: self.details,
        })
    }
}

/// When a card issued `today` expires: the same month, [`bank_identity::CARD_YEARS`]
/// years on.
pub fn issued_card_expiry(today: NaiveDate) -> (u8, u16) {
    use chrono::Datelike;
    let month = u8::try_from(today.month()).unwrap_or(12);
    let year = u16::try_from(today.year()).unwrap_or(2000) + bank_identity::CARD_YEARS;
    (month, year)
}

// ---- EXT-: external funding accounts ----

/// Body of `POST /v1/external-accounts`. New accounts start `active`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewExternalAccount {
    pub name: String,
    /// ISO 4217 code. Bank accounts must hold their kind's currency (it's filled in if
    /// empty; a wire account picks one of [`WIRE_CURRENCIES`]); a card's currency is its
    /// default. Lowercase is accepted.
    #[serde(default)]
    pub currency: String,
    pub details: NewAccountDetails,
    /// Who it's for: an Identity user name. Only an admin may name someone else; absent
    /// means whoever is signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

/// The kind-specific part of a new external account, tagged by `"kind"`. UK, EU and
/// other foreign accounts are all stored as `foreign_bank`, with their scheme.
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
    OtherBank {
        country: String,
        bic: String,
        account_number: Sensitive,
    },
    /// No longer opened: a card issued elsewhere is a bill now (see [`CARDS_ARE_BILLS`]).
    /// The kind is still recognized so the refusal can say where to go instead; anything
    /// sent with it (a card number) is dropped unread.
    Card {},
}

/// Why a new external card is refused.
pub const CARDS_ARE_BILLS: &str = "cards issued elsewhere aren't added here any more: a card is a bill, so add it under Bills with its issuer as the biller and the card number as your account number";

impl NewAccountDetails {
    pub fn kind(&self) -> AccountKind {
        match self {
            Self::UsBank { .. } => AccountKind::UsBank,
            Self::UkBank { .. } | Self::EuBank { .. } | Self::OtherBank { .. } => {
                AccountKind::ForeignBank
            }
            Self::Card { .. } => AccountKind::Card,
        }
    }

    pub fn scheme(&self) -> Option<ForeignScheme> {
        match self {
            Self::UkBank { .. } => Some(ForeignScheme::Bacs),
            Self::EuBank { .. } => Some(ForeignScheme::Sepa),
            Self::OtherBank { .. } => Some(ForeignScheme::Wire),
            Self::UsBank { .. } | Self::Card { .. } => None,
        }
    }
}

/// A new external account that passed every check, normalized: what the Broker stores.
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
    /// A US bank account at this Bank (its routing number): the identity a deposit
    /// account with that number has (`bank:<number>`). The Broker stores its keyed hash,
    /// and pays the payee by book into that deposit.
    pub book_identity: Option<Sensitive>,
}

impl NewExternalAccount {
    /// Normalize and check everything. `bank` gives the Bank's own routing number (a
    /// payee with it is someone here). The Broker enforces this on every open; the
    /// component calls it too, to check its form first.
    pub fn validate(self, bank: &BankIdentity) -> Result<ValidAccount, String> {
        if let NewAccountDetails::Card {} = self.details {
            return Err(CARDS_ARE_BILLS.into());
        }
        let name = clean_name(&self.name)?;
        let kind = self.details.kind();
        let scheme = self.details.scheme();
        let mut currency = self.currency.trim().to_ascii_uppercase();
        let fixed = match (kind, scheme) {
            (AccountKind::UsBank, _) => Some("USD"),
            (_, Some(ForeignScheme::Bacs)) => Some("GBP"),
            (_, Some(ForeignScheme::Sepa)) => Some("EUR"),
            _ => None,
        };
        let label = match scheme {
            Some(ForeignScheme::Bacs) => "UK bank",
            Some(ForeignScheme::Sepa) => "EU bank",
            _ => kind.label(),
        };
        match fixed {
            Some(fixed) if currency.is_empty() => currency = fixed.to_string(),
            Some(fixed) if currency != fixed => {
                return Err(format!("{label} accounts hold {fixed}"));
            }
            Some(_) => {}
            None if scheme == Some(ForeignScheme::Wire) => {
                if !WIRE_CURRENCIES.contains(&currency.as_str()) {
                    return Err(format!(
                        "wire accounts hold one of {}",
                        WIRE_CURRENCIES.join(", ")
                    ));
                }
            }
            None => check_currency(&currency)?,
        }

        let mut details = AccountDetails {
            scheme,
            ..Default::default()
        };
        // The identity strings are the ones used before the account families, so an
        // account carried over from then is still recognized as a duplicate.
        let mut book_identity = None;
        let (number, identity) = match self.details {
            NewAccountDetails::UsBank {
                routing_number,
                account_number,
                account_type,
            } => {
                let routing = account_rules::routing_number(&routing_number)?;
                let number = account_rules::us_account_number(&account_number)?;
                // Someone at this Bank: a payee like any other, paid by book once the
                // Broker finds the deposit account with this number.
                if routing == bank.routing_number {
                    book_identity = Some(Sensitive::new(format!("bank:{}", number.expose())));
                }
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
            NewAccountDetails::OtherBank {
                country,
                bic,
                account_number,
            } => {
                let country = account_rules::wire_country(&country)?;
                let bic = account_rules::wire_bic(&bic, &country)?;
                let number = account_rules::foreign_account_number(&account_number)?;
                let identity = format!("wire:{bic}:{}", number.expose());
                details.country = Some(country);
                details.bic = Some(bic);
                (number, identity)
            }
            NewAccountDetails::Card {} => return Err(CARDS_ARE_BILLS.into()),
        };
        details.number_masked = number.masked();
        Ok(ValidAccount {
            name,
            currency,
            kind,
            details,
            number,
            identity: Sensitive::new(identity),
            book_identity,
        })
    }
}

// ---- BIL-: billing accounts ----

/// Body of `POST /v1/billing-accounts`: a biller the Bank's customers pay, in USD, by
/// One person's account with a biller from the directory (`billers`): paid by ACH or by
/// check, whichever the biller is paid by at the time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewBillingAccount {
    /// The biller, from `GET /v1/billers?q=`.
    pub biller_id: i64,
    /// The customer's account number with the biller: it goes in the ACH entry or on the
    /// check's memo line, so the biller knows whose bill is paid.
    pub customer_number: Sensitive,
    /// What to call it ("Electric", "My Visa"); the biller's name if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    /// Who it's for: an Identity user name. Only an admin may name someone else; absent
    /// means whoever is signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

/// The longest customer number: the individual ID field of a NACHA CIE entry, which is
/// how bill payments go by ACH. Long enough for a card number (12–19 digits) when the
/// biller is the card's issuer.
pub const MAX_CUSTOMER_NUMBER_LEN: usize = 22;

/// A new billing account that passed every check.
#[derive(Debug)]
pub struct ValidBillingAccount {
    pub biller_id: i64,
    /// The nickname, if one was given.
    pub nickname: Option<String>,
    pub number: Sensitive,
    pub number_masked: String,
    /// The biller and the customer's number: a keyed hash of it refuses the same bill
    /// twice.
    pub identity: Sensitive,
}

impl NewBillingAccount {
    pub fn validate(self) -> Result<ValidBillingAccount, String> {
        let nickname = match self.nickname.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(n) => Some(clean_name(n)?),
        };
        if self.biller_id <= 0 {
            return Err("biller_id must be a biller's id".into());
        }
        let number = Sensitive::new(
            self.customer_number
                .compact()
                .expose()
                .replace('-', "")
                .to_ascii_uppercase(),
        );
        let n = number.expose();
        if !(1..=MAX_CUSTOMER_NUMBER_LEN).contains(&n.len())
            || !n.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Err(format!(
                "the customer number must be 1 to {MAX_CUSTOMER_NUMBER_LEN} letters and digits"
            ));
        }
        let identity = bill_identity(self.biller_id, &number);
        Ok(ValidBillingAccount {
            biller_id: self.biller_id,
            nickname,
            number_masked: number.masked(),
            number,
            identity,
        })
    }
}

/// What a bill's fingerprint is taken of: its biller and the customer number (as
/// [`NewBillingAccount::validate`] leaves it).
pub fn bill_identity(biller_id: i64, number: &Sensitive) -> Sensitive {
    Sensitive::new(format!("bill:{biller_id}:{}", number.expose()))
}

/// Body of `PUT /v1/{family}/{id}/owner` (admins only).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountOwnerChange {
    /// The Identity user name it now belongs to.
    pub owner: String,
}

/// Body of `PATCH /v1/{family}/{id}`.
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

    fn bank() -> BankIdentity {
        BankIdentity::default()
    }

    fn us() -> NewExternalAccount {
        NewExternalAccount {
            owner: None,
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
    fn families_from_references() {
        assert_eq!(
            AccountFamily::of_ref("ACC-00001001"),
            Some(AccountFamily::Bank)
        );
        assert_eq!(
            AccountFamily::of_ref("EXT-00001001"),
            Some(AccountFamily::External)
        );
        assert_eq!(
            AccountFamily::of_ref("BIL-000010011"),
            Some(AccountFamily::Billing)
        );
        for bad in [
            "ACC-1001",
            "XYZ-00001001",
            "ACC00001001",
            "ACC-0000100a",
            "",
        ] {
            assert_eq!(AccountFamily::of_ref(bad), None, "{bad}");
        }
        assert_eq!(AccountFamily::Billing.reference(42), "BIL-00000042");
        for k in AccountKind::ALL {
            assert!(AccountFamily::ALL.contains(&k.family()));
        }
    }

    #[test]
    fn validates_a_us_account() {
        let a = us().validate(&bank()).unwrap();
        assert_eq!(a.name, "Jane Doe");
        assert_eq!(a.currency, "USD", "filled in from the kind");
        assert_eq!(a.kind, AccountKind::UsBank);
        assert_eq!(a.details.routing_number.as_deref(), Some("021000021"));
        assert_eq!(a.details.number_masked, "XXXXX6789");
        assert_eq!(a.number.expose(), "123456789");
        assert_eq!(a.identity.expose(), "us_bank:021000021:123456789");
    }

    #[test]
    fn someone_at_this_bank_is_a_payee_but_its_cards_are_refused() {
        let mut a = us();
        a.details = NewAccountDetails::UsBank {
            routing_number: bank_identity::DEFAULT_ROUTING_NUMBER.into(),
            account_number: Sensitive::new("0123456789"),
            account_type: UsAccountType::Checking,
        };
        let v = a.validate(&bank()).unwrap();
        assert_eq!(
            v.book_identity
                .as_ref()
                .map(|i| i.expose().to_string())
                .as_deref(),
            Some("bank:0123456789"),
            "the identity a deposit with that number has"
        );
        assert!(us().validate(&bank()).unwrap().book_identity.is_none());
    }

    #[test]
    fn bank_accounts_hold_their_kind_s_currency() {
        let mut a = us();
        a.currency = "eur".into();
        assert_eq!(
            a.validate(&bank()).unwrap_err(),
            "US bank accounts hold USD"
        );
        let mut a = us();
        a.currency = "usd".into();
        assert!(a.validate(&bank()).is_ok());
    }

    #[test]
    fn validates_foreign_and_card_accounts() {
        let uk = NewExternalAccount {
            owner: None,
            name: "Sam Smith".into(),
            currency: "GBP".into(),
            details: NewAccountDetails::UkBank {
                sort_code: "12-34-56".into(),
                account_number: Sensitive::new("31415926"),
            },
        }
        .validate(&bank())
        .unwrap();
        assert_eq!(uk.kind, AccountKind::ForeignBank);
        assert_eq!(uk.details.scheme, Some(ForeignScheme::Bacs));
        assert_eq!(uk.details.sort_code.as_deref(), Some("123456"));
        assert_eq!(uk.details.number_masked, "XXXX5926");
        assert_eq!(uk.identity.expose(), "uk_bank:123456:31415926");

        let eu = NewExternalAccount {
            owner: None,
            name: "Max Mustermann".into(),
            currency: String::new(),
            details: NewAccountDetails::EuBank {
                iban: Sensitive::new("DE89 3704 0044 0532 0130 00"),
                bic: "cobadeffxxx".into(),
            },
        }
        .validate(&bank())
        .unwrap();
        assert_eq!(eu.currency, "EUR");
        assert_eq!(eu.details.scheme, Some(ForeignScheme::Sepa));
        assert_eq!(eu.details.country.as_deref(), Some("DE"));
        assert_eq!(eu.details.bic.as_deref(), Some("COBADEFFXXX"));

        let wire = || NewExternalAccount {
            owner: None,
            name: "Tanaka Taro".into(),
            currency: "jpy".into(),
            details: NewAccountDetails::OtherBank {
                country: "jp".into(),
                bic: "MHCBJPJT".into(),
                account_number: Sensitive::new("1234-5678901"),
            },
        };
        let w = wire().validate(&bank()).unwrap();
        assert_eq!(w.currency, "JPY");
        assert_eq!(w.details.scheme, Some(ForeignScheme::Wire));
        assert_eq!(w.details.country.as_deref(), Some("JP"));
        assert_eq!(w.number.expose(), "12345678901");
        let mut bad = wire();
        bad.currency = "USD".into();
        assert!(bad.validate(&bank()).unwrap_err().contains("CAD"));
        let mut bad = wire();
        bad.details = NewAccountDetails::OtherBank {
            country: "CA".into(),
            bic: "MHCBJPJT".into(),
            account_number: Sensitive::new("12345678"),
        };
        assert!(bad.validate(&bank()).unwrap_err().contains("not CA"));
        let mut bad = wire();
        bad.details = NewAccountDetails::OtherBank {
            country: "DE".into(),
            bic: "COBADEFF".into(),
            account_number: Sensitive::new("12345678"),
        };
        assert!(bad.validate(&bank()).unwrap_err().contains("SEPA"));
    }

    #[test]
    fn cards_issued_elsewhere_are_bills_now() {
        // Still understood, so the refusal can say where to go; the number is never read.
        let body = r#"{"name":"A","currency":"USD","details":{"kind":"card","card_number":"4242424242424242","exp_month":12,"exp_year":2030}}"#;
        let new: NewExternalAccount = serde_json::from_str(body).unwrap();
        assert!(matches!(new.details, NewAccountDetails::Card {}));
        assert_eq!(new.validate(&bank()).unwrap_err(), CARDS_ARE_BILLS);
    }

    #[test]
    fn rejects_bad_input() {
        let cases: [fn(&mut NewExternalAccount); 6] = [
            |a| a.name = "   ".into(),
            |a| a.name = "A".repeat(MAX_NAME_LEN + 1),
            |a| a.name = "Jane\0Doe".into(),
            |a| a.name = "Jane\u{1b}Doe".into(),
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
            assert!(a.validate(&bank()).is_err(), "case {i} should be rejected");
        }
    }

    #[test]
    fn validates_bank_and_billing_accounts() {
        let ok = NewBankAccount {
            owner: None,
            name: " Jane  Doe".into(),
            details: NewBankAccountDetails::CreditCard {
                credit_limit_minor: 500_000,
            },
        }
        .validate()
        .unwrap();
        assert_eq!(ok.name, "Jane Doe");
        assert_eq!(ok.kind(), AccountKind::CreditCard);
        for limit in [0, -1, MAX_CREDIT_LIMIT_MINOR + 1] {
            let bad = NewBankAccount {
                owner: None,
                name: "Jane".into(),
                details: NewBankAccountDetails::CreditCard {
                    credit_limit_minor: limit,
                },
            };
            assert!(bad.validate().is_err(), "{limit}");
        }
        assert_eq!(issued_card_expiry(today()), (11, 2030));

        let bill = NewBillingAccount {
            owner: None,
            nickname: Some("  Electric  bill ".into()),
            biller_id: 7,
            customer_number: Sensitive::new("98-7654 321"),
        }
        .validate()
        .unwrap();
        assert_eq!(bill.nickname.as_deref(), Some("Electric bill"));
        assert_eq!(bill.number.expose(), "987654321");
        assert_eq!(bill.number_masked, "XXXXX4321");
        assert_eq!(bill.identity.expose(), "bill:7:987654321");
        // A card number is a customer number too, when the biller is its issuer.
        let card = NewBillingAccount {
            owner: None,
            nickname: None,
            biller_id: 7,
            customer_number: Sensitive::new("4242 4242 4242 4242"),
        }
        .validate()
        .unwrap();
        assert_eq!(card.number.expose(), "4242424242424242");
        for (biller_id, number) in [(0, "123"), (7, ""), (7, "12345678901234567890123")] {
            let bad = NewBillingAccount {
                owner: None,
                nickname: None,
                biller_id,
                customer_number: Sensitive::new(number),
            };
            assert!(bad.validate().is_err(), "{biller_id} {number}");
        }
    }

    #[test]
    fn displays() {
        let v = us().validate(&bank()).unwrap();
        let a = Account {
            id: 1,
            account_ref: "EXT-00001001".into(),
            name: v.name,
            currency: v.currency,
            status: AccountStatus::Active,
            kind: v.kind,
            details: v.details,
            owner: "alice".into(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            balance_minor: None,
            held_minor: None,
            product: None,
            certificate: None,
        };
        assert_eq!(a.available_minor(), None);
        assert_eq!(a.kind_label(), "US bank · Checking");
        assert_eq!(a.bank_code().as_deref(), Some("021000021"));
        assert_eq!(a.number_display(), "XXXXX6789");
        assert_eq!(a.family(), AccountFamily::External);
        assert_eq!(
            a.short_label(),
            "EXT-00001001 · Jane Doe · US bank XXXXX6789 · USD"
        );
        assert_eq!(group4("XXXXXXXXXXXX1111"), "XXXX XXXX XXXX 1111");
    }

    /// The JSON the components send, for every kind (the Broker decodes exactly this).
    #[test]
    fn decodes_every_kind_from_json() {
        let bodies = [
            r#"{"name":"A","details":{"kind":"us_bank","routing_number":"021000021","account_number":"123456789","account_type":"checking"}}"#,
            r#"{"name":"A","details":{"kind":"uk_bank","sort_code":"12-34-56","account_number":"31415926"}}"#,
            r#"{"name":"Jürgen","details":{"kind":"eu_bank","iban":"DE89 3704 0044 0532 0130 00","bic":"COBADEFFXXX"}}"#,
            r#"{"name":"Café Lumière","details":{"kind":"eu_bank","iban":"FR1420041010050500013M02606"}}"#,
            r#"{"name":"A","currency":"CAD","details":{"kind":"other_bank","country":"CA","bic":"ROYCCAT2","account_number":"0001234567"}}"#,
        ];
        for body in bodies {
            let new: NewExternalAccount =
                serde_json::from_str(body).unwrap_or_else(|e| panic!("{body}: {e}"));
            new.validate(&bank())
                .unwrap_or_else(|e| panic!("{body}: {e}"));
        }
        let bank_bodies = [
            r#"{"name":"A","details":{"kind":"deposit","account_type":"savings"}}"#,
            r#"{"name":"A","details":{"kind":"deposit","product_id":3}}"#,
            r#"{"name":"A","details":{"kind":"credit_card","credit_limit_minor":100000}}"#,
        ];
        for body in bank_bodies {
            let new: NewBankAccount =
                serde_json::from_str(body).unwrap_or_else(|e| panic!("{body}: {e}"));
            new.validate().unwrap_or_else(|e| panic!("{body}: {e}"));
        }
        let neither: NewBankAccount =
            serde_json::from_str(r#"{"name":"A","details":{"kind":"deposit"}}"#).unwrap();
        assert!(neither.validate().is_err());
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
        assert_eq!(
            AccountStatus::allowed_from(Closed),
            vec![PendingFunding, Active, Dormant, Frozen]
        );
        assert_eq!(AccountStatus::allowed_from(Active), vec![Frozen]);
        assert!(AccountStatus::allowed_from(Frozen) == vec![Active, Dormant]);
        // Only the Broker makes a deposit dormant, and reactivating is its own step: an
        // admin may still freeze or close one.
        assert!(!Active.can_become(Dormant));
        assert!(!Dormant.can_become(Active));
        assert!(Dormant.can_become(Frozen) && Dormant.can_become(Closed));
        assert!(AccountStatus::allowed_from(Dormant).is_empty());
        assert_eq!("dormant".parse::<AccountStatus>(), Ok(Dormant));
        // Pending funding becomes active by itself, never by request, and nothing goes back.
        assert!(!PendingFunding.can_become(Active));
        assert!(!PendingFunding.can_become(Frozen));
        assert!(AccountStatus::allowed_from(PendingFunding).is_empty());
        assert_eq!(
            "pending_funding".parse::<AccountStatus>(),
            Ok(PendingFunding)
        );
    }

    #[test]
    fn opening_deposits() {
        let d = |source: &str, amount_minor| OpeningDeposit {
            source: source.into(),
            amount_minor,
        };
        assert!(d("cash", 10_000).validate().is_ok());
        assert!(d("ACC-00001001", 10_000).validate().is_ok());
        assert!(d("EXT-00001001", 1).validate().is_ok());
        assert!(d("BIL-00001001", 10_000).validate().is_err());
        assert!(d("ACC-", 10_000).validate().is_err());
        assert!(d("ACC-12x", 10_000).validate().is_err());
        assert!(d("cash", 0).validate().is_err());
        assert!(
            d("cash", crate::ledger::MAX_POSTING_MINOR + 1)
                .validate()
                .is_err()
        );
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
        for f in AccountFamily::ALL {
            assert_eq!(f.as_str().parse::<AccountFamily>().unwrap(), f);
        }
        for s in ForeignScheme::ALL {
            assert_eq!(s.as_str().parse::<ForeignScheme>().unwrap(), s);
        }
    }
}
