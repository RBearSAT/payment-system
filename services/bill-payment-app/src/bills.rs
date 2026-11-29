//! The My bills and Billers tabs:
//!
//! | Method | Path                 | What                                                    |
//! |--------|----------------------|---------------------------------------------------------|
//! | GET    | `/bills`             | BIL- bills + add-bill (`?q=` searches the directory, `?biller=` picks one, `?add=1` opens it) |
//! | POST   | `/bills`             | Add a bill, then back to the list                       |
//! | POST   | `/bills/{id}/status` | Freeze / unfreeze / close a bill (admins)               |
//! | POST   | `/bills/{id}/owner`  | Give a bill to someone else (admins)                    |
//! | GET    | `/billers`           | Search the directory + your billers waiting for review (admins: all of it, `?status=review` the review list) + add-biller form |
//! | POST   | `/billers`           | Add a biller (private, paid by check; admins may add bank details: shared) |
//! | POST   | `/billers/{id}`      | Correct a biller, add bank details, retire it (admins)  |
//! | POST   | `/billers/{id}/clear` | Clear a private biller for electronic payment: its bank details (admins) |
//! | POST   | `/billers/{id}/merge` | Merge a private biller into a shared one (admins)      |
//!
//! Everyone sees only their own bills, and adds them for themselves; an admin sees them
//! all, with their owners, and may add one for someone else, freeze, close or give one
//! away. Anyone may search the directory and add a biller with its mailing address: it's
//! private to them, paid by check, until an admin reviews it and clears it for electronic
//! payment (bank details: shared with everyone from then on), or merges it into the
//! shared biller it copies. Only admins correct, clear, merge or retire a biller. The
//! Broker enforces all of that; the page only offers what's allowed.
//!
//! Every write ends in a redirect (Post/Redirect/Get). A rejected form is re-shown with
//! the user's input and the reason, **except** the customer number and the biller's
//! account number: those are never echoed back into a page.
//!
//! These pages were the Bills and Billers tabs of External accounts until phase 9; it
//! sends their old paths here.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use common::{
    accounts::{Account, AccountFamily, AccountStatus, NewBillingAccount, UsAccountType},
    billers::{
        Biller, BillerCategory, BillerChange, BillerList, BillerStatus, MailingAddress, NewBiller,
        NewBillerBank, PaidBy,
    },
    broker::BrokerError,
    owner_groups::{self, OwnerHead},
    sensitive::Sensitive,
    webapp::{AppContext, AppInfo, Notice, PageError, Tab, capitalize, render},
};
use serde::Deserialize;

/// How many bills the list shows (newest first).
pub(crate) const LIST_LIMIT: i64 = 50;

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/bills", get(list_bills).post(create_bill))
        .route("/bills/{id}/status", post(change_bill_status))
        .route("/bills/{id}/owner", post(change_bill_owner))
        .route("/billers", get(directory).post(create_directory_biller))
        .route("/billers/{id}", post(change_directory_biller))
        .route("/billers/{id}/clear", post(clear_directory_biller))
        .route("/billers/{id}/merge", post(merge_directory_biller))
}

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

fn tabs(base: &str, active: Option<AccountStatus>) -> Vec<Tab> {
    let all = Tab {
        label: "All",
        href: base.into(),
        active: active.is_none(),
    };
    let by_status = AccountStatus::ALL.into_iter().map(|s| Tab {
        label: match s {
            AccountStatus::Active => "Active",
            AccountStatus::Frozen => "Frozen",
            AccountStatus::Closed => "Closed",
        },
        href: format!("{base}?status={s}"),
        active: active == Some(s),
    });
    std::iter::once(all).chain(by_status).collect()
}

fn with_filter(base: String, filter: Option<AccountStatus>) -> String {
    match filter {
        Some(s) => format!("{base}?status={s}"),
        None => base,
    }
}

pub(crate) fn parse_filter(raw: Option<&str>) -> Result<Option<AccountStatus>, PageError> {
    match raw {
        None | Some("") => Ok(None),
        Some(s) => s.parse().map(Some).map_err(PageError::BadRequest),
    }
}

/// What to say at the top of the list after a redirect.
enum Done {
    Opened(i64),
    Changed(i64, AccountStatus),
    GivenTo(i64),
}

fn notice_for(bills: &[Account], done: Option<Done>, error: Option<Notice>) -> Option<Notice> {
    // Name the bill by its reference, looked up from the list (not echoed from the URL).
    let find = |id: i64| bills.iter().find(|a| a.id == id);
    let label = |id: i64| {
        find(id)
            .map(|a| format!("Bill {}", a.account_ref))
            .unwrap_or_else(|| format!("Bill #{id}"))
    };
    error.or(match done {
        Some(Done::Opened(id)) => Some(Notice::info(format!("{} opened.", label(id)))),
        Some(Done::Changed(id, s)) => Some(Notice::info(format!("{} is now {s}.", label(id)))),
        Some(Done::GivenTo(id)) => Some(Notice::info(
            find(id)
                .map(|a| format!("Bill {} now belongs to {}.", a.account_ref, a.owner))
                .unwrap_or_else(|| format!("Bill #{id} has a new owner.")),
        )),
        None => None,
    })
}

fn page_status(form_error: &Option<String>, notice: &Option<Notice>) -> StatusCode {
    if form_error.is_some() || notice.as_ref().is_some_and(|n| n.is_error) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    }
}

#[derive(Deserialize)]
struct StatusForm {
    status: String,
    /// The list's current status tab, so we can return to it.
    #[serde(default)]
    filter: String,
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
struct BillsQuery {
    status: Option<String>,
    /// Searching the directory for a biller to add a bill with.
    q: Option<String>,
    /// The biller chosen for a new bill.
    biller: Option<i64>,
    /// Open the add-bill form (from "Add a bill" on Pay a bill).
    add: Option<String>,
    opened: Option<i64>,
    changed: Option<i64>,
    to: Option<String>,
    given: Option<i64>,
}

impl BillsQuery {
    fn done(&self) -> Option<Done> {
        match (
            self.opened,
            self.changed,
            self.to.as_deref().map(str::parse),
            self.given,
        ) {
            (Some(id), _, _, _) => Some(Done::Opened(id)),
            (_, Some(id), Some(Ok(status)), _) => Some(Done::Changed(id, status)),
            (_, _, _, Some(id)) => Some(Done::GivenTo(id)),
            _ => None,
        }
    }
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

/// What the bill form shows again: never the customer number.
#[derive(Default)]
pub struct BillValues {
    nickname: String,
    owner: String,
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

/// Where the add-bill form is: searching the directory, or a biller chosen.
enum AddBill {
    /// Nothing typed yet, or a search with its results (or why it couldn't run).
    Search {
        q: String,
        results: Vec<BillerRow>,
        error: Option<String>,
    },
    Chosen(Box<BillerRow>),
}

impl AddBill {
    /// The search form, with nothing typed yet.
    fn empty() -> Self {
        Self::Search {
            q: String::new(),
            results: Vec::new(),
            error: None,
        }
    }
}

#[derive(Template)]
#[template(path = "bills.html")]
struct BillsPage {
    app: &'static AppInfo,
    tabs: Vec<Tab>,
    filter: Option<AccountStatus>,
    rows: Vec<Row>,
    limit: i64,
    notice: Option<Notice>,
    add: AddBill,
    form: BillValues,
    form_error: Option<String>,
    form_open: bool,
    admin: bool,
}

fn bills_url() -> String {
    format!("{}/bills", common::webapp::base())
}

fn directory_url() -> String {
    format!("{}/billers", common::webapp::base())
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

#[allow(clippy::too_many_arguments)]
async fn bills_page(
    ctx: &AppContext,
    filter: Option<AccountStatus>,
    done: Option<Done>,
    error: Option<Notice>,
    add: AddBill,
    form: BillValues,
    form_error: Option<String>,
    form_open: bool,
) -> Result<Response, PageError> {
    let bills = ctx
        .broker
        .list_accounts(&[AccountFamily::Billing], filter, LIST_LIMIT)
        .await?;
    let notice = notice_for(&bills, done, error);
    let status = page_status(&form_error, &notice);
    let admin = common::users::acting_is_admin();
    let page = render(BillsPage {
        app: ctx.app,
        tabs: tabs(&bills_url(), filter),
        filter,
        rows: if admin {
            // Each owner's bills together, under a heading.
            owner_groups::group(bills, "bill")
                .into_iter()
                .map(|(head, b)| Row {
                    head,
                    ..Row::new(b, admin)
                })
                .collect()
        } else {
            bills.into_iter().map(|b| Row::new(b, admin)).collect()
        },
        limit: LIST_LIMIT,
        notice,
        form_open: form_open || form_error.is_some(),
        add,
        form,
        form_error,
        admin,
    })?;
    Ok((status, page).into_response())
}

async fn list_bills(
    State(ctx): State<AppContext>,
    Query(q): Query<BillsQuery>,
) -> Result<Response, PageError> {
    let filter = parse_filter(q.status.as_deref())?;
    let done = q.done();
    let (add, open) = match (q.biller, q.q.as_deref().map(str::trim)) {
        (Some(id), _) => match ctx.broker.get_biller(id).await {
            Ok(b) => (AddBill::Chosen(Box::new(b.into())), true),
            Err(BrokerError::NotFound) => (
                AddBill::Search {
                    q: String::new(),
                    results: Vec::new(),
                    error: Some(format!("Biller {id} isn't in the directory.")),
                },
                true,
            ),
            Err(e) => return Err(e.into()),
        },
        (None, Some(text)) if !text.is_empty() => {
            let (results, error) = match search(&ctx, text).await? {
                Ok(r) => (r, None),
                Err(why) => (Vec::new(), Some(why)),
            };
            (
                AddBill::Search {
                    q: text.to_string(),
                    results,
                    error,
                },
                true,
            )
        }
        _ => (AddBill::empty(), q.add.is_some()),
    };
    bills_page(
        &ctx,
        filter,
        done,
        None,
        add,
        BillValues::default(),
        None,
        open,
    )
    .await
}

async fn create_bill(
    State(ctx): State<AppContext>,
    Form(form): Form<BillForm>,
) -> Result<Response, PageError> {
    let values = BillValues {
        nickname: form.nickname.clone(),
        owner: form.owner.clone(),
    };
    let new = NewBillingAccount {
        biller_id: form.biller_id,
        nickname: Some(form.nickname).filter(|n| !n.trim().is_empty()),
        customer_number: form.customer_number,
        owner: owner_field(&form.owner),
    };
    if let Err(msg) = new.clone().validate() {
        return bill_again(&ctx, new.biller_id, values, msg).await;
    }
    match ctx.broker.create_billing_account(&new).await {
        Ok(account) => {
            Ok(Redirect::to(&format!("{}?opened={}", bills_url(), account.id)).into_response())
        }
        Err(BrokerError::Rejected(msg)) => bill_again(&ctx, new.biller_id, values, msg).await,
        Err(e) => Err(e.into()),
    }
}

/// Back to the chosen biller with the reason (the customer number not filled in).
async fn bill_again(
    ctx: &AppContext,
    biller_id: i64,
    values: BillValues,
    msg: String,
) -> Result<Response, PageError> {
    let add = match ctx.broker.get_biller(biller_id).await {
        Ok(b) => AddBill::Chosen(Box::new(b.into())),
        Err(_) => AddBill::empty(),
    };
    bills_page(
        ctx,
        None,
        None,
        None,
        add,
        values,
        Some(capitalize(&msg)),
        true,
    )
    .await
}

async fn change_bill_status(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<StatusForm>,
) -> Result<Response, PageError> {
    let filter = parse_filter(Some(&form.filter))?;
    let next: AccountStatus = form.status.parse().map_err(PageError::BadRequest)?;
    match ctx
        .broker
        .change_account_status(AccountFamily::Billing, id, next)
        .await
    {
        Ok(_) => {
            let back = with_filter(bills_url(), filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}changed={id}&to={next}")).into_response())
        }
        Err(BrokerError::Rejected(_)) => {
            let account = ctx.broker.get_account(AccountFamily::Billing, id).await?;
            bills_page(
                &ctx,
                filter,
                None,
                Some(refusal(&account, next)),
                AddBill::empty(),
                BillValues::default(),
                None,
                false,
            )
            .await
        }
        Err(e) => Err(e.into()),
    }
}

// ---- The biller directory ----

#[derive(Deserialize)]
struct DirectoryQuery {
    q: Option<String>,
    /// Admins: `review`, `active` or `retired`; all if absent.
    status: Option<String>,
    added: Option<i64>,
    changed: Option<i64>,
    /// After a merge: the shared biller it went into.
    merged: Option<i64>,
}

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

/// What the add-biller form shows again: never the account number.
#[derive(Default)]
pub struct BillerValues {
    name: String,
    category: String,
    line1: String,
    line2: String,
    city: String,
    state: String,
    postal_code: String,
    routing_number: String,
    account_type: String,
}

impl From<&BillerForm> for BillerValues {
    fn from(f: &BillerForm) -> Self {
        Self {
            name: f.name.clone(),
            category: f.category.clone(),
            line1: f.line1.clone(),
            line2: f.line2.clone(),
            city: f.city.clone(),
            state: f.state.clone(),
            postal_code: f.postal_code.clone(),
            routing_number: f.routing_number.clone(),
            account_type: f.account_type.clone(),
        }
    }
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

#[derive(Template)]
#[template(path = "billers.html")]
struct DirectoryPage {
    app: &'static AppInfo,
    notice: Option<Notice>,
    q: String,
    search_error: Option<String>,
    /// Search results, or (admins, no search) every biller or the review list.
    rows: Vec<BillerRow>,
    /// Whether `rows` is a search's results (rather than the whole directory).
    searched: bool,
    /// Admins: `rows` is the review list (private billers).
    reviewing: bool,
    /// Users: the billers they added that are still private.
    mine: Vec<BillerRow>,
    status_tabs: Vec<Tab>,
    form: BillerValues,
    form_error: Option<String>,
    form_open: bool,
    categories: &'static [BillerCategory],
    account_types: &'static [UsAccountType],
    admin: bool,
}

fn directory_tabs(active: DirectoryView) -> Vec<Tab> {
    let base = directory_url();
    [
        ("All", DirectoryView::All(None), ""),
        ("Waiting for review", DirectoryView::Review, "review"),
        (
            "Active",
            DirectoryView::All(Some(BillerStatus::Active)),
            "active",
        ),
        (
            "Retired",
            DirectoryView::All(Some(BillerStatus::Retired)),
            "retired",
        ),
    ]
    .into_iter()
    .map(|(label, view, param)| Tab {
        label,
        href: if param.is_empty() {
            base.clone()
        } else {
            format!("{base}?status={param}")
        },
        active: active == view,
    })
    .collect()
}

fn rows_of(billers: Vec<Biller>) -> Vec<BillerRow> {
    billers.into_iter().map(BillerRow::from).collect()
}

#[allow(clippy::too_many_arguments)]
async fn directory_page(
    ctx: &AppContext,
    q: Option<&str>,
    view: DirectoryView,
    notice: Option<Notice>,
    form: BillerValues,
    form_error: Option<String>,
    form_open: bool,
) -> Result<Response, PageError> {
    let admin = common::users::acting_is_admin();
    let q = q.map(str::trim).filter(|q| !q.is_empty());
    let (rows, search_error) = match q {
        Some(text) => match search(ctx, text).await? {
            Ok(r) => (r, None),
            Err(why) => (Vec::new(), Some(why)),
        },
        // Admins see the whole directory (or the review list); users search it.
        None if admin => (
            rows_of(
                ctx.broker
                    .list_billers(match view {
                        DirectoryView::All(status) => BillerList::All(status),
                        DirectoryView::Review => BillerList::Review,
                    })
                    .await?,
            ),
            None,
        ),
        None => (Vec::new(), None),
    };
    // A user's own private billers: only they (and admins) can find them.
    let mine = if admin {
        Vec::new()
    } else {
        rows_of(ctx.broker.list_billers(BillerList::Mine).await?)
    };
    let error = form_error.is_some()
        || search_error.is_some()
        || notice.as_ref().is_some_and(|n| n.is_error);
    let page = render(DirectoryPage {
        app: ctx.app,
        notice,
        q: q.unwrap_or_default().to_string(),
        search_error,
        rows,
        searched: q.is_some(),
        reviewing: admin && q.is_none() && view == DirectoryView::Review,
        mine,
        status_tabs: directory_tabs(view),
        form_open: form_open || form_error.is_some(),
        form,
        form_error,
        categories: &BillerCategory::ALL,
        account_types: &UsAccountType::ALL,
        admin,
    })?;
    let code = if error {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    Ok((code, page).into_response())
}

async fn directory(
    State(ctx): State<AppContext>,
    Query(q): Query<DirectoryQuery>,
) -> Result<Response, PageError> {
    let view = DirectoryView::parse(q.status.as_deref())?;
    // Named by the Broker, not echoed from the URL.
    let notice = match (q.added, q.changed, q.merged) {
        (Some(id), _, _) => ctx.broker.get_biller(id).await.ok().map(|b| added(&b)),
        (_, Some(id), _) => ctx.broker.get_biller(id).await.ok().map(|b| saved(&b)),
        (_, _, Some(id)) => ctx.broker.get_biller(id).await.ok().map(|b| merged(&b)),
        _ => None,
    }
    .map(Notice::info);
    directory_page(
        &ctx,
        q.q.as_deref(),
        view,
        notice,
        BillerValues::default(),
        None,
        false,
    )
    .await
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

async fn create_directory_biller(
    State(ctx): State<AppContext>,
    Form(form): Form<BillerForm>,
) -> Result<Response, PageError> {
    let values = BillerValues::from(&form);
    let again = |msg: String| {
        let ctx = ctx.clone();
        async move {
            directory_page(
                &ctx,
                None,
                DirectoryView::All(None),
                None,
                values,
                Some(capitalize(&msg)),
                true,
            )
            .await
        }
    };
    let category = match form.category.parse() {
        Ok(c) => c,
        Err(_) => return again("choose what kind of biller it is".into()).await,
    };
    let bank = match form.bank() {
        Ok(b) => b,
        Err(msg) => return again(msg).await,
    };
    let new = NewBiller {
        name: form.name.clone(),
        category,
        address: form.address(),
        bank,
    };
    if let Err(msg) = new.clone().normalized() {
        return again(msg).await;
    }
    match ctx.broker.create_biller(&new).await {
        Ok(b) => Ok(Redirect::to(&format!("{}?added={}", directory_url(), b.id)).into_response()),
        Err(BrokerError::Rejected(msg)) => again(msg).await,
        Err(e) => Err(e.into()),
    }
}

async fn change_directory_biller(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<BillerForm>,
) -> Result<Response, PageError> {
    let refused = |msg: String| {
        let ctx = ctx.clone();
        async move {
            let notice = Some(Notice::error(format!("Biller {id}: {}", capitalize(&msg))));
            directory_page(
                &ctx,
                None,
                DirectoryView::All(None),
                notice,
                BillerValues::default(),
                None,
                false,
            )
            .await
        }
    };
    let category = match form.category.parse() {
        Ok(c) => Some(c),
        Err(_) => return refused("choose what kind of biller it is".into()).await,
    };
    let bank = match form.bank() {
        Ok(b) => b,
        Err(msg) => return refused(msg).await,
    };
    let status = match form.status.as_str() {
        "" => None,
        s => match s.parse() {
            Ok(s) => Some(s),
            Err(msg) => return refused(msg).await,
        },
    };
    let change = BillerChange {
        name: Some(form.name.clone()),
        category,
        address: Some(form.address()),
        bank,
        status,
    };
    match ctx.broker.change_biller(id, &change).await {
        Ok(_) => Ok(Redirect::to(&format!("{}?changed={id}", directory_url())).into_response()),
        Err(BrokerError::Rejected(msg)) => refused(msg).await,
        Err(e) => Err(e.into()),
    }
}

// ---- POST /bills/{id}/owner ----

#[derive(Deserialize)]
struct OwnerForm {
    #[serde(default)]
    owner: String,
    /// The list's current status tab, so we can return to it.
    #[serde(default)]
    filter: String,
}

/// Give bill `id` to the owner in the form (admins), then back to the list.
async fn change_bill_owner(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<OwnerForm>,
) -> Result<Response, PageError> {
    let filter = parse_filter(Some(&form.filter))?;
    match ctx
        .broker
        .change_account_owner(AccountFamily::Billing, id, form.owner.trim())
        .await
    {
        Ok(_) => {
            let back = with_filter(bills_url(), filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}given={id}")).into_response())
        }
        Err(BrokerError::Rejected(msg)) => {
            let notice = Some(Notice::error(capitalize(&msg)));
            bills_page(
                &ctx,
                filter,
                None,
                notice,
                AddBill::empty(),
                BillValues::default(),
                None,
                false,
            )
            .await
        }
        Err(e) => Err(e.into()),
    }
}

// ---- POST /billers/{id}/clear, /billers/{id}/merge (admins, from the review list) ----

/// Back to the review list with why the Broker refused.
async fn review_refused(ctx: &AppContext, id: i64, msg: &str) -> Result<Response, PageError> {
    let notice = Some(Notice::error(format!("Biller {id}: {}", capitalize(msg))));
    directory_page(
        ctx,
        None,
        DirectoryView::Review,
        notice,
        BillerValues::default(),
        None,
        false,
    )
    .await
}

/// Clear a private biller for electronic payment: its bank details, nothing else. It's
/// shared with everyone from then on.
async fn clear_directory_biller(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<BillerForm>,
) -> Result<Response, PageError> {
    let bank = match form.bank() {
        Ok(Some(b)) => b,
        Ok(None) => {
            return review_refused(&ctx, id, "type its routing and account number").await;
        }
        Err(msg) => return review_refused(&ctx, id, &msg).await,
    };
    let change = BillerChange {
        name: None,
        category: None,
        address: None,
        bank: Some(bank),
        status: None,
    };
    match ctx.broker.change_biller(id, &change).await {
        Ok(_) => Ok(Redirect::to(&format!("{}?changed={id}", directory_url())).into_response()),
        Err(BrokerError::Rejected(msg)) => review_refused(&ctx, id, &msg).await,
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct MergeForm {
    #[serde(default)]
    into: String,
}

async fn merge_directory_biller(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<MergeForm>,
) -> Result<Response, PageError> {
    let Ok(into) = form.into.trim().parse::<i64>() else {
        return review_refused(
            &ctx,
            id,
            "give the number of the shared biller to merge it into",
        )
        .await;
    };
    match ctx.broker.merge_biller(id, into).await {
        Ok(b) => Ok(Redirect::to(&format!("{}?merged={}", directory_url(), b.id)).into_response()),
        Err(BrokerError::Rejected(msg)) => review_refused(&ctx, id, &msg).await,
        Err(e) => Err(e.into()),
    }
}
