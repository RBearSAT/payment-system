//! External accounts: the rules behind its API ([`crate::api`]; the React frontend draws
//! the page at `/accounts/external`), and the old paths that moved:
//!
//! | Method | Path                     | What                                                |
//! |--------|--------------------------|-----------------------------------------------------|
//! | any    | `/bills…`, `/billers…` | Moved: 308 to the same path in Bill Payment     |
//!
//! Everyone sees only their own accounts, and adds them for themselves; an admin sees
//! them all, with their owners, and may add one for someone else, freeze, close or give
//! one away. The Broker enforces all of that; the API only offers what's allowed. Bills
//! and billers are in Bill Payment (they were tabs here until phase 9).
//!
//! The account number or IBAN goes in and is never sent back: accounts are shown by
//! reference with masked numbers, and this app never sees a full number again after
//! sending it to the Broker.

use axum::{
    Router,
    extract::{Path, RawQuery},
    response::Redirect,
    routing::any,
};
use common::{
    accounts::{
        Account, AccountKind, AccountStatus, ForeignScheme, NewAccountDetails, NewExternalAccount,
    },
    owner_groups::{self, OwnerHead},
    sensitive::Sensitive,
    webapp::{AppContext, Notice, PageError},
};
use serde::Deserialize;

/// How many accounts the list shows (newest first).
pub(crate) const LIST_LIMIT: i64 = 50;

pub fn routes() -> Router<AppContext> {
    Router::new()
        // Moved to Bill Payment in phase 9.
        .route("/bills", any(|q| moved("/bills".into(), q)))
        .route(
            "/bills/{*rest}",
            any(|Path(rest): Path<String>, q| moved(format!("/bills/{rest}"), q)),
        )
        .route("/billers", any(|q| moved("/billers".into(), q)))
        .route(
            "/billers/{*rest}",
            any(|Path(rest): Path<String>, q| moved(format!("/billers/{rest}"), q)),
        )
}

/// The kinds the open-account form offers. UK, EU and other foreign accounts are all
/// `foreign_bank` once opened; the form needs different fields for each.
// Named like the API kinds they post (us_bank, uk_bank, ...), so all end in "Bank".
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    UsBank,
    UkBank,
    EuBank,
    OtherBank,
}

impl FormKind {
    const ALL: [Self; 4] = [Self::UsBank, Self::UkBank, Self::EuBank, Self::OtherBank];

    fn as_str(self) -> &'static str {
        match self {
            Self::UsBank => "us_bank",
            Self::UkBank => "uk_bank",
            Self::EuBank => "eu_bank",
            Self::OtherBank => "other_bank",
        }
    }
}

impl std::fmt::Display for FormKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for FormKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| format!("unknown kind of account {s:?}"))
    }
}

// ---- The list ----

/// One account, formatted for display, with the actions its status allows.
pub(crate) struct Row {
    /// Admins: the owner's heading, on their first row.
    pub(crate) head: Option<OwnerHead>,
    pub(crate) id: i64,
    pub(crate) account_ref: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    /// Routing number, sort code or BIC, in full ("" for cards).
    pub(crate) bank_code: String,
    pub(crate) bank_code_label: &'static str,
    /// Always masked, e.g. "XXXXX6789".
    pub(crate) number: String,
    pub(crate) currency: String,
    pub(crate) status: AccountStatus,
    pub(crate) opened: String,
    /// Who it belongs to (shown to admins).
    pub(crate) owner: String,
    pub(crate) can_freeze: bool,
    pub(crate) can_unfreeze: bool,
    pub(crate) can_close: bool,
}

impl From<Account> for Row {
    fn from(a: Account) -> Self {
        let s = a.status;
        Self {
            head: None,
            id: a.id,
            kind: a.kind_label(),
            bank_code: a.bank_code().unwrap_or_default(),
            bank_code_label: match (a.kind, a.details.scheme) {
                (AccountKind::UsBank, _) => "Routing",
                (_, Some(ForeignScheme::Bacs)) => "Sort code",
                (_, Some(_)) => "BIC",
                _ => "",
            },
            number: a.number_display(),
            opened: a.created_at.format("%Y-%m-%d").to_string(),
            owner: a.owner,
            account_ref: a.account_ref,
            name: a.name,
            currency: a.currency,
            status: s,
            can_freeze: s.can_become(AccountStatus::Frozen),
            can_unfreeze: s == AccountStatus::Frozen && s.can_become(AccountStatus::Active),
            can_close: s.can_become(AccountStatus::Closed),
        }
    }
}

pub(crate) fn parse_filter(raw: Option<&str>) -> Result<Option<AccountStatus>, PageError> {
    match raw {
        None | Some("") => Ok(None),
        Some(s) => s.parse().map(Some).map_err(PageError::BadRequest),
    }
}

/// The rows a person may act on: only admins freeze or close, so a user's page offers
/// neither.
pub(crate) fn rows(accounts: Vec<Account>, admin: bool) -> Vec<Row> {
    // An admin's: each owner's together, under a heading.
    let grouped = if admin {
        owner_groups::group(accounts, "account")
    } else {
        accounts.into_iter().map(|a| (None, a)).collect()
    };
    grouped
        .into_iter()
        .map(|(head, a)| {
            let mut r = Row::from(a);
            r.head = head;
            r
        })
        .map(|mut r| {
            if !admin {
                r.can_freeze = false;
                r.can_unfreeze = false;
                r.can_close = false;
            }
            r
        })
        .collect()
}

// ---- Opening one ----

/// The open-account form as posted. The sensitive fields are [`Sensitive`], so they
/// can't be logged by accident, and they aren't part of [`FormValues`], so they can't be
/// shown again.
#[derive(Deserialize)]
pub struct OpenForm {
    #[serde(default)]
    pub(crate) kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    currency: String,
    #[serde(default)]
    routing_number: String,
    #[serde(default)]
    account_type: String,
    #[serde(default)]
    sort_code: String,
    #[serde(default)]
    bic: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    account_number: Sensitive,
    #[serde(default)]
    iban: Sensitive,
    /// Admins only: whose account it is (blank: the admin's own).
    #[serde(default)]
    owner: String,
}

impl OpenForm {
    pub(crate) fn to_new_account(&self, kind: FormKind) -> Result<NewExternalAccount, String> {
        let details = match kind {
            FormKind::UsBank => NewAccountDetails::UsBank {
                routing_number: self.routing_number.clone(),
                account_number: self.account_number.clone(),
                account_type: self.account_type.parse()?,
            },
            FormKind::UkBank => NewAccountDetails::UkBank {
                sort_code: self.sort_code.clone(),
                account_number: self.account_number.clone(),
            },
            FormKind::EuBank => NewAccountDetails::EuBank {
                iban: self.iban.clone(),
                bic: self.bic.clone(),
            },
            FormKind::OtherBank => NewAccountDetails::OtherBank {
                country: self.country.clone(),
                bic: self.bic.clone(),
                account_number: self.account_number.clone(),
            },
        };
        Ok(NewExternalAccount {
            name: self.name.clone(),
            currency: self.currency.clone(),
            details,
            owner: owner_field(&self.owner),
        })
    }
}

// ---- Status changes ----

/// Why a status change was refused, in words.
pub(crate) fn refusal(account: &Account, next: AccountStatus) -> Notice {
    Notice::error(if account.status == next {
        format!(
            "Account {} is already {}.",
            account.account_ref, account.status
        )
    } else {
        format!(
            "Account {} is {} and can't be {}.",
            account.account_ref,
            account.status,
            match next {
                AccountStatus::Active => "unfrozen",
                AccountStatus::Frozen => "frozen",
                AccountStatus::Closed => "closed",
                AccountStatus::PendingFunding => "made pending",
                AccountStatus::Dormant => "made dormant",
            }
        )
    })
}

// ---- Bills and billers: moved to Bill Payment ----

/// Where the Bills and Billers tabs went in phase 9.
const BILL_PAYMENT: &str = "/money/bill-payments";

/// An old Bills or Billers address: the same page in Bill Payment (308, so a form posted
/// from a page loaded before the move still lands).
async fn moved(path: String, RawQuery(query): RawQuery) -> Redirect {
    let query = query.map(|q| format!("?{q}")).unwrap_or_default();
    Redirect::permanent(&format!("{BILL_PAYMENT}{path}{query}"))
}

/// An owner typed into a form: blank means the person signed in.
fn owner_field(raw: &str) -> Option<String> {
    let owner = raw.trim();
    (!owner.is_empty()).then(|| owner.to_string())
}

// ---- Owners ----
