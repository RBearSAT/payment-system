//! My bills and the biller directory: the rules behind Bill Payment's API
//! ([`crate::bill_api`]; the React frontend draws the pages at `/money/bill-payments/bills`
//! and `/money/bill-payments/billers`).
//!
//! Everyone sees only their own bills, and adds them for themselves; an admin sees them
//! all, with their owners, and may add one for someone else, freeze, close or give one
//! away. Anyone may search the directory and add a biller with its mailing address: it's
//! private to them, paid by check, until an admin reviews it and clears it for electronic
//! payment (bank details: shared with everyone from then on), or merges it into the
//! shared biller it copies. Only admins correct, clear, merge or retire a biller. The
//! Broker enforces all of that; the API only offers what's allowed.
//!
//! The customer number and the biller's account number go in and are never sent back.

use common::{
    accounts::{Account, AccountStatus},
    billers::{Biller, BillerList, BillerStatus, MailingAddress, NewBillerBank, PaidBy},
    broker::BrokerError,
    owner_groups::OwnerHead,
    sensitive::Sensitive,
    webapp::{AppContext, Notice, PageError, capitalize},
};
use serde::Deserialize;

/// How many bills the list shows (newest first).
pub(crate) const LIST_LIMIT: i64 = 50;

/// One bill, formatted for display, with the actions its status allows.
pub(crate) struct Row {
    /// Admins: the owner's heading, on their first row.
    pub(crate) head: Option<OwnerHead>,
    pub(crate) id: i64,
    pub(crate) account_ref: String,
    /// Its nickname.
    pub(crate) name: String,
    /// The biller's name.
    pub(crate) kind: String,
    /// Always masked, e.g. "XXXX2345".
    pub(crate) number: String,
    pub(crate) status: AccountStatus,
    pub(crate) opened: String,
    /// Who it belongs to (shown to admins).
    pub(crate) owner: String,
    pub(crate) can_freeze: bool,
    pub(crate) can_unfreeze: bool,
    pub(crate) can_close: bool,
}

impl Row {
    /// Only admins freeze or close, so a user's page offers neither.
    pub(crate) fn new(a: Account, admin: bool) -> Self {
        let s = a.status;
        Self {
            head: None,
            id: a.id,
            kind: a.kind_label(),
            number: a.number_display(),
            opened: a.created_at.format("%Y-%m-%d").to_string(),
            owner: a.owner,
            account_ref: a.account_ref,
            name: a.name,
            status: s,
            can_freeze: admin && s.can_become(AccountStatus::Frozen),
            can_unfreeze: admin
                && s == AccountStatus::Frozen
                && s.can_become(AccountStatus::Active),
            can_close: admin && s.can_become(AccountStatus::Closed),
        }
    }
}

pub(crate) fn parse_filter(raw: Option<&str>) -> Result<Option<AccountStatus>, PageError> {
    match raw {
        None | Some("") => Ok(None),
        Some(s) => s.parse().map(Some).map_err(PageError::BadRequest),
    }
}

/// Why a status change was refused, in words.
pub(crate) fn refusal(account: &Account, next: AccountStatus) -> Notice {
    Notice::error(if account.status == next {
        format!(
            "Bill {} is already {}.",
            account.account_ref, account.status
        )
    } else {
        format!(
            "Bill {} is {} and can't be {}.",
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

// ---- Bills ----

/// An owner typed into a form: blank means the person signed in.
pub(crate) fn owner_field(raw: &str) -> Option<String> {
    let owner = raw.trim();
    (!owner.is_empty()).then(|| owner.to_string())
}

#[derive(Deserialize)]
pub struct BillForm {
    #[serde(default)]
    pub(crate) biller_id: i64,
    #[serde(default)]
    pub(crate) nickname: String,
    #[serde(default)]
    pub(crate) customer_number: Sensitive,
    /// Admins only: whose bill it is (blank: the admin's own).
    #[serde(default)]
    pub(crate) owner: String,
}

/// A biller, formatted for display.
pub(crate) struct BillerRow {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) category: &'static str,
    pub(crate) address: String,
    pub(crate) city: String,
    pub(crate) paid_by: &'static str,
    pub(crate) electronic: bool,
    pub(crate) retired: bool,
    /// Admins only: "Routing 021000021 · Checking · XXXXXX0001".
    pub(crate) bank: String,
    /// Admins, private billers: who added it.
    pub(crate) added_by: String,
    /// Admins, private billers: the shared biller it likely copies.
    pub(crate) duplicate_of: Option<i64>,
    /// Admins: the current values, for the edit form.
    pub(crate) raw: Biller,
}

impl From<Biller> for BillerRow {
    fn from(b: Biller) -> Self {
        Self {
            id: b.id,
            name: b.name.clone(),
            category: b.category.label(),
            address: b.address.one_line(),
            city: format!("{}, {}", b.address.city, b.address.state),
            paid_by: b.paid_by.label(),
            electronic: b.paid_by == PaidBy::Ach,
            retired: b.status == BillerStatus::Retired,
            bank: b
                .bank
                .as_ref()
                .map(|k| {
                    format!(
                        "Routing {} · {} · {}",
                        k.routing_number,
                        k.account_type.label(),
                        k.number_masked
                    )
                })
                .unwrap_or_default(),
            added_by: b.added_by.clone().unwrap_or_default(),
            duplicate_of: b.duplicate_of,
            raw: b,
        }
    }
}

/// Search the directory, as the bill and directory pages do: an error is the reason, to
/// show (too short, say).
pub(crate) async fn search(
    ctx: &AppContext,
    q: &str,
) -> Result<Result<Vec<BillerRow>, String>, PageError> {
    match ctx.broker.list_billers(BillerList::Search(q)).await {
        Ok(found) => Ok(Ok(found.into_iter().map(BillerRow::from).collect())),
        Err(BrokerError::Rejected(msg)) => Ok(Err(capitalize(&msg))),
        Err(e) => Err(e.into()),
    }
}

// ---- The biller directory ----

/// Which part of the directory an admin's list shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectoryView {
    All(Option<BillerStatus>),
    /// Private billers, waiting for review.
    Review,
}

impl DirectoryView {
    pub(crate) fn parse(raw: Option<&str>) -> Result<Self, PageError> {
        match raw {
            None | Some("") => Ok(Self::All(None)),
            Some("review") => Ok(Self::Review),
            Some(s) => Ok(Self::All(Some(s.parse().map_err(PageError::BadRequest)?))),
        }
    }
}

/// The add-biller form, and (admins) the edit form: name, category, address and, for
/// admins, bank details.
#[derive(Deserialize, Default)]
pub struct BillerForm {
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) category: String,
    #[serde(default)]
    pub(crate) line1: String,
    #[serde(default)]
    pub(crate) line2: String,
    #[serde(default)]
    pub(crate) city: String,
    #[serde(default)]
    pub(crate) state: String,
    #[serde(default)]
    pub(crate) postal_code: String,
    /// Admins only: the biller's bank details (all three, or none).
    #[serde(default)]
    pub(crate) routing_number: String,
    #[serde(default)]
    pub(crate) account_number: Sensitive,
    #[serde(default)]
    pub(crate) account_type: String,
    /// The edit form only: `active` or `retired`.
    #[serde(default)]
    pub(crate) status: String,
}

impl BillerForm {
    pub(crate) fn address(&self) -> MailingAddress {
        MailingAddress {
            line1: self.line1.clone(),
            line2: self.line2.clone(),
            city: self.city.clone(),
            state: self.state.clone(),
            postal_code: self.postal_code.clone(),
        }
    }

    /// Bank details, if any were typed: all three are needed.
    pub(crate) fn bank(&self) -> Result<Option<NewBillerBank>, String> {
        let any = !self.routing_number.trim().is_empty()
            || !self.account_number.expose().trim().is_empty();
        if !any {
            return Ok(None);
        }
        let account_type = self
            .account_type
            .parse()
            .map_err(|_| "choose checking or savings for the biller's account".to_string())?;
        Ok(Some(NewBillerBank {
            routing_number: self.routing_number.clone(),
            account_number: self.account_number.clone(),
            account_type,
        }))
    }
}

/// What to say once biller `b` is added (the API says the same).
pub(crate) fn added(b: &Biller) -> String {
    if b.is_shared() {
        format!(
            "{} is in the directory for everyone, paid {}. Add your bill with it on the My bills tab.",
            b.name,
            b.paid_by.label()
        )
    } else {
        format!(
            "{} is added for you only, paid {}. Add your bill with it on the My bills tab. \
             Once the Bank has reviewed it and added its bank details, it's paid electronically \
             and everyone can find it.",
            b.name,
            b.paid_by.label()
        )
    }
}

/// Once biller `b` is corrected or cleared.
pub(crate) fn saved(b: &Biller) -> String {
    format!(
        "{} saved: paid {}{}.",
        b.name,
        b.paid_by.label(),
        if b.status == BillerStatus::Retired {
            ", retired"
        } else if b.is_shared() {
            ", shared with everyone"
        } else {
            ""
        }
    )
}

/// Once a private biller is merged into shared biller `b`.
pub(crate) fn merged(b: &Biller) -> String {
    format!(
        "Merged into {} (biller {}): its bills are paid {} from now on.",
        b.name,
        b.id,
        b.paid_by.label()
    )
}

// ---- POST /bills/{id}/owner ----

// ---- POST /billers/{id}/clear, /billers/{id}/merge (admins, from the review list) ----
