//! The Account Management pages, for the Bank's own accounts (ACC-):
//!
//! | Method | Path                     | What                                                |
//! |--------|--------------------------|-----------------------------------------------------|
//! | GET    | `/`                      | Account list (`?status=` tabs) + open-account form (`?new=credit_card` picks the kind) |
//! | POST   | `/accounts`              | Open an account, then back to the list              |
//! | POST   | `/accounts/{id}/status`  | Freeze / unfreeze / close, then back to the list (admins) |
//! | POST   | `/accounts/{id}/owner`   | Give it to someone else, then back to the list (admins) |
//!
//! Everyone sees only their own accounts and opens them for themselves; an admin sees
//! them all, with their owners, and may open one for someone else, freeze, close or give
//! one away. The Broker enforces all of that; the page only offers what's allowed.
//!
//! The Bank issues each account's number (and a credit card's card number and expiry)
//! itself, so the form only asks for the holder and the kind. Accounts at other banks
//! and billers are under Money, at `/money/accounts`. Numbers are only ever shown
//! masked: this app never sees a full one.
//!
//! Every write ends in a redirect (Post/Redirect/Get), so refreshing never resubmits a
//! form.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use common::{
    accounts::{
        Account, AccountFamily, AccountKind, AccountStatus, NewBankAccount, NewBankAccountDetails,
        UsAccountType,
    },
    bank_identity::CURRENCY,
    broker::BrokerError,
    money::{format_amount, parse_amount},
    webapp::{
        AppContext, AppInfo, HomeLine, HomeSummary, Notice, PageError, Tab, capitalize, render,
    },
};
use serde::Deserialize;

/// How many accounts the list shows (newest first).
const LIST_LIMIT: i64 = 50;

/// The kinds the Bank opens.
const KINDS: [AccountKind; 2] = [AccountKind::Deposit, AccountKind::CreditCard];

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/", get(list))
        .route("/accounts", post(create))
        .route("/accounts/{id}/status", post(change_status))
        .route("/accounts/{id}/owner", post(change_owner))
        .route("/summary.json", get(summary_json))
}

/// Headline numbers for this function's card on the Bank's home page.
async fn summary_json(State(ctx): State<AppContext>) -> Result<axum::Json<HomeSummary>, PageError> {
    let s = ctx.broker.summary().await?;
    let line = |label: &str, status| HomeLine {
        label: label.into(),
        value: s
            .account_count(Some(AccountFamily::Bank), status)
            .to_string(),
    };
    Ok(axum::Json(HomeSummary {
        lines: vec![
            line("Active", AccountStatus::Active),
            line("Frozen", AccountStatus::Frozen),
        ],
    }))
}

// ---- View models ----

#[derive(Template)]
#[template(path = "accounts.html")]
struct AccountsPage {
    app: &'static AppInfo,
    tabs: Vec<Tab>,
    filter: Option<AccountStatus>,
    rows: Vec<Row>,
    limit: i64,
    notice: Option<Notice>,
    /// One tab per account kind for the open-account form.
    kind_tabs: Vec<Tab>,
    form: FormValues,
    form_error: Option<String>,
    /// Open the form section (after a rejected submit, or when a kind was picked).
    form_open: bool,
    /// An admin: show owners, the owner field and the admin's actions.
    admin: bool,
}

/// One account, formatted for display, with the actions its status allows.
struct Row {
    id: i64,
    account_ref: String,
    name: String,
    kind: String,
    /// Deposit: the routing number; credit card: its expiry.
    detail_label: &'static str,
    detail: String,
    /// Always masked, e.g. "XXXXXX0007".
    number: String,
    /// A credit card's limit, e.g. "5,000.00"; "" for deposits.
    limit: String,
    currency: String,
    status: AccountStatus,
    opened: String,
    /// Who it belongs to (shown to admins).
    owner: String,
    can_freeze: bool,
    can_unfreeze: bool,
    can_close: bool,
}

impl From<Account> for Row {
    fn from(a: Account) -> Self {
        let s = a.status;
        let d = &a.details;
        let (detail_label, detail) = match (a.kind, d.card_exp_month, d.card_exp_year) {
            (AccountKind::CreditCard, Some(m), Some(y)) => ("Expires", format!("{m:02}/{y}")),
            _ => ("Routing", d.routing_number.clone().unwrap_or_default()),
        };
        Self {
            id: a.id,
            kind: a.kind_label(),
            detail_label,
            detail,
            number: a.number_display(),
            limit: d
                .credit_limit_minor
                .map(|l| format_amount(l, &a.currency))
                .unwrap_or_default(),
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

fn tabs(active: Option<AccountStatus>) -> Vec<Tab> {
    let all = Tab {
        label: "All",
        href: common::webapp::base().into(),
        active: active.is_none(),
    };
    let by_status = AccountStatus::ALL.into_iter().map(|s| Tab {
        label: match s {
            AccountStatus::Active => "Active",
            AccountStatus::Frozen => "Frozen",
            AccountStatus::Closed => "Closed",
        },
        href: list_url(Some(s)),
        active: active == Some(s),
    });
    std::iter::once(all).chain(by_status).collect()
}

fn kind_tabs(active: AccountKind) -> Vec<Tab> {
    KINDS
        .into_iter()
        .map(|k| Tab {
            label: k.label(),
            href: format!("{}?new={k}#open", common::webapp::base()),
            active: k == active,
        })
        .collect()
}

fn list_url(filter: Option<AccountStatus>) -> String {
    match filter {
        Some(s) => format!("{}?status={s}", common::webapp::base()),
        None => common::webapp::base().into(),
    }
}

fn parse_filter(raw: Option<&str>) -> Result<Option<AccountStatus>, PageError> {
    match raw {
        None | Some("") => Ok(None),
        Some(s) => s.parse().map(Some).map_err(PageError::BadRequest),
    }
}

fn parse_kind(raw: &str) -> Result<AccountKind, PageError> {
    let kind: AccountKind = raw.parse().map_err(PageError::BadRequest)?;
    if KINDS.contains(&kind) {
        Ok(kind)
    } else {
        Err(PageError::BadRequest(format!(
            "the Bank doesn't open {} accounts here: accounts at other banks are under Money",
            kind.label()
        )))
    }
}

/// What to say at the top of the list after a redirect.
enum Done {
    Opened(i64),
    Changed(i64, AccountStatus),
    GivenTo(i64),
}

async fn list_page(
    ctx: &AppContext,
    filter: Option<AccountStatus>,
    done: Option<Done>,
    error: Option<Notice>,
    form: FormValues,
    form_error: Option<String>,
    form_open: bool,
) -> Result<Response, PageError> {
    let accounts = ctx
        .broker
        .list_accounts(&[AccountFamily::Bank], filter, LIST_LIMIT)
        .await?;

    // Name the account by its reference, looked up from the list (not echoed from the URL).
    let label = |id: i64| {
        accounts
            .iter()
            .find(|a| a.id == id)
            .map(|a| format!("Account {}", a.account_ref))
            .unwrap_or_else(|| format!("Account #{id}"))
    };
    let notice = error.or(match done {
        Some(Done::Opened(id)) => Some(Notice::info(format!("{} opened.", label(id)))),
        Some(Done::Changed(id, s)) => Some(Notice::info(format!("{} is now {s}.", label(id)))),
        Some(Done::GivenTo(id)) => Some(Notice::info(
            accounts
                .iter()
                .find(|a| a.id == id)
                .map(|a| format!("Account {} now belongs to {}.", a.account_ref, a.owner))
                .unwrap_or_else(|| format!("Account #{id} has a new owner.")),
        )),
        None => None,
    });
    let admin = common::users::acting_is_admin();

    let status = if form_error.is_some() || notice.as_ref().is_some_and(|n| n.is_error) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    let page = render(AccountsPage {
        app: ctx.app,
        tabs: tabs(filter),
        filter,
        rows: accounts
            .into_iter()
            .map(Row::from)
            .map(|mut r| {
                // Only admins freeze or close: a user's page offers neither.
                if !admin {
                    r.can_freeze = false;
                    r.can_unfreeze = false;
                    r.can_close = false;
                }
                r
            })
            .collect(),
        limit: LIST_LIMIT,
        notice,
        kind_tabs: kind_tabs(form.kind),
        form_open: form_open || form_error.is_some(),
        form,
        form_error,
        admin,
    })?;
    Ok((status, page).into_response())
}

// ---- GET / ----

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
    /// Which kind of account the open-account form is for.
    new: Option<String>,
    opened: Option<i64>,
    changed: Option<i64>,
    to: Option<String>,
    given: Option<i64>,
}

async fn list(
    State(ctx): State<AppContext>,
    Query(q): Query<ListQuery>,
) -> Result<Response, PageError> {
    let filter = parse_filter(q.status.as_deref())?;
    let (kind, form_open) = match q.new.as_deref() {
        None | Some("") => (AccountKind::Deposit, false),
        Some(k) => (parse_kind(k)?, true),
    };
    let done = match (
        q.opened,
        q.changed,
        q.to.as_deref().map(str::parse),
        q.given,
    ) {
        (Some(id), _, _, _) => Some(Done::Opened(id)),
        (_, Some(id), Some(Ok(status)), _) => Some(Done::Changed(id, status)),
        (_, _, _, Some(id)) => Some(Done::GivenTo(id)),
        _ => None,
    };
    list_page(
        &ctx,
        filter,
        done,
        None,
        FormValues::new(kind),
        None,
        form_open,
    )
    .await
}

// ---- POST /accounts ----

/// The open-account form as posted (and as shown again after a refusal: nothing in it
/// is sensitive, the Bank issues the numbers).
#[derive(Deserialize)]
pub struct OpenForm {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    account_type: String,
    #[serde(default)]
    credit_limit: String,
    /// Admins only: whose account it is (blank: the admin's own).
    #[serde(default)]
    owner: String,
}

pub struct FormValues {
    kind: AccountKind,
    name: String,
    account_type: String,
    credit_limit: String,
    owner: String,
    currency: &'static str,
}

impl FormValues {
    fn new(kind: AccountKind) -> Self {
        Self {
            kind,
            name: String::new(),
            account_type: UsAccountType::Checking.as_str().into(),
            credit_limit: String::new(),
            owner: String::new(),
            currency: CURRENCY,
        }
    }
}

impl OpenForm {
    fn values(&self, kind: AccountKind) -> FormValues {
        FormValues {
            kind,
            name: self.name.clone(),
            account_type: self.account_type.clone(),
            credit_limit: self.credit_limit.clone(),
            owner: self.owner.clone(),
            currency: CURRENCY,
        }
    }

    fn to_new_account(&self, kind: AccountKind) -> Result<NewBankAccount, String> {
        let details = match kind {
            AccountKind::CreditCard => NewBankAccountDetails::CreditCard {
                credit_limit_minor: parse_amount(&self.credit_limit, CURRENCY)
                    .map_err(|e| format!("credit limit: {e}"))?,
            },
            _ => NewBankAccountDetails::Deposit {
                account_type: self.account_type.parse()?,
            },
        };
        let owner = self.owner.trim();
        Ok(NewBankAccount {
            name: self.name.clone(),
            details,
            owner: (!owner.is_empty()).then(|| owner.to_string()),
        })
    }
}

async fn create(
    State(ctx): State<AppContext>,
    Form(form): Form<OpenForm>,
) -> Result<Response, PageError> {
    let kind = parse_kind(&form.kind)?;
    let rejected = |msg: String| {
        let values = form.values(kind);
        let ctx = ctx.clone();
        async move { list_page(&ctx, None, None, None, values, Some(capitalize(&msg)), true).await }
    };

    let new = match form.to_new_account(kind) {
        Ok(new) => new,
        Err(msg) => return rejected(msg).await,
    };
    // Same rules as the Broker, so most mistakes are caught before anything is sent.
    if let Err(msg) = new.clone().validate() {
        return rejected(msg).await;
    }
    match ctx.broker.create_bank_account(&new).await {
        Ok(account) => {
            Ok(
                Redirect::to(&format!("{}?opened={}", common::webapp::base(), account.id))
                    .into_response(),
            )
        }
        Err(BrokerError::Rejected(msg)) => rejected(msg).await,
        Err(e) => Err(e.into()),
    }
}

// ---- POST /accounts/{id}/status ----

#[derive(Deserialize)]
struct StatusForm {
    status: String,
    /// The list's current status tab, so we can return to it.
    #[serde(default)]
    filter: String,
}

async fn change_status(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<StatusForm>,
) -> Result<Response, PageError> {
    let filter = parse_filter(Some(&form.filter))?;
    let next: AccountStatus = form.status.parse().map_err(PageError::BadRequest)?;

    match ctx
        .broker
        .change_account_status(AccountFamily::Bank, id, next)
        .await
    {
        Ok(_) => {
            let back = list_url(filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}changed={id}&to={next}")).into_response())
        }
        // E.g. it was closed in the meantime: re-show the list with the reason.
        Err(BrokerError::Rejected(_)) => {
            let account = ctx.broker.get_account(AccountFamily::Bank, id).await?;
            let notice = Notice::error(if account.status == next {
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
                    }
                )
            });
            list_page(
                &ctx,
                filter,
                None,
                Some(notice),
                FormValues::new(AccountKind::Deposit),
                None,
                false,
            )
            .await
        }
        Err(e) => Err(e.into()),
    }
}

// ---- POST /accounts/{id}/owner ----

#[derive(Deserialize)]
struct OwnerForm {
    #[serde(default)]
    owner: String,
    /// The list's current status tab, so we can return to it.
    #[serde(default)]
    filter: String,
}

async fn change_owner(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<OwnerForm>,
) -> Result<Response, PageError> {
    let filter = parse_filter(Some(&form.filter))?;
    match ctx
        .broker
        .change_account_owner(AccountFamily::Bank, id, form.owner.trim())
        .await
    {
        Ok(_) => {
            let back = list_url(filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}given={id}")).into_response())
        }
        Err(BrokerError::Rejected(msg)) => {
            list_page(
                &ctx,
                filter,
                None,
                Some(Notice::error(capitalize(&msg))),
                FormValues::new(AccountKind::Deposit),
                None,
                false,
            )
            .await
        }
        Err(e) => Err(e.into()),
    }
}
