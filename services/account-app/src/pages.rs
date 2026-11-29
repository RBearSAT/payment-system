//! The Account Management pages, for the Bank's own accounts (ACC-):
//!
//! | Method | Path                     | What                                                |
//! |--------|--------------------------|-----------------------------------------------------|
//! | GET    | `/`                      | Account list (`?status=` tabs) + open-account form (`?new=credit_card` picks the kind) |
//! | POST   | `/accounts`              | Open an account, then back to the list              |
//! | POST   | `/accounts/{id}/status`  | Freeze / unfreeze / close, then back to the list (admins) |
//! | POST   | `/accounts/{id}/owner`   | Give it to someone else, then back to the list (admins) |
//! | GET    | `/accounts/{id}`         | Its statement: what was posted to it, newest first  |
//! | POST   | `/accounts/{id}/deposit` | Cash paid into a deposit, then back to the list (admins) |
//! | POST   | `/accounts/{id}/charge`  | A purchase on a card, then back to the list (admins) |
//!
//! Each account shows its balance from the Broker's ledger: a deposit what's in it (and
//! what it may spend, less payments out still on their way), a card what's owed on it.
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
    Form, Json, Router,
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
    ledger::{CardCharge, CashDeposit, StatementLine},
    money::{format_amount, parse_amount},
    owner_groups::{self, OwnerHead},
    webapi::ApiError,
    webapp::{
        AppContext, AppInfo, HomeLine, HomeSummary, Notice, PageError, Tab, capitalize, render,
    },
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// How many accounts the list shows (newest first).
pub(crate) const LIST_LIMIT: i64 = 50;

/// The kinds the Bank opens.
const KINDS: [AccountKind; 2] = [AccountKind::Deposit, AccountKind::CreditCard];

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/", get(list))
        .route("/accounts", post(create))
        .route("/accounts/{id}/status", post(change_status))
        .route("/accounts/{id}/owner", post(change_owner))
        .route("/accounts/{id}", get(statement))
        .route("/accounts/{id}/deposit", post(cash_deposit))
        .route("/accounts/{id}/charge", post(card_charge))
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
pub(crate) struct Row {
    pub(crate) id: i64,
    pub(crate) account_ref: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    /// Deposit: the routing number; credit card: its expiry.
    pub(crate) detail_label: &'static str,
    pub(crate) detail: String,
    /// Always masked, e.g. "XXXXXX0007".
    pub(crate) number: String,
    /// A credit card's limit, e.g. "5,000.00"; "" for deposits.
    pub(crate) limit: String,
    /// "Balance" (a deposit) or "Owed" (a card).
    pub(crate) balance_label: &'static str,
    /// What's in it, or owed on it, e.g. "10,000.00".
    pub(crate) balance: String,
    /// A deposit with payments out on their way: what it may spend; else "".
    pub(crate) available: String,
    pub(crate) is_card: bool,
    pub(crate) currency: String,
    pub(crate) status: AccountStatus,
    pub(crate) opened: String,
    /// Who it belongs to (shown to admins).
    pub(crate) owner: String,
    pub(crate) can_freeze: bool,
    pub(crate) can_unfreeze: bool,
    pub(crate) can_close: bool,
    /// Admins: the owner's heading, on their first row.
    pub(crate) head: Option<OwnerHead>,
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
            balance_label: if a.kind == AccountKind::CreditCard {
                "Owed"
            } else {
                "Balance"
            },
            balance: a
                .owed_minor()
                .or(a.balance_minor)
                .map(|m| format_amount(m, &a.currency))
                .unwrap_or_default(),
            available: match (a.kind, a.held_minor, a.available_minor()) {
                (AccountKind::Deposit, Some(h), Some(av)) if h != 0 => {
                    format_amount(av, &a.currency)
                }
                _ => String::new(),
            },
            is_card: a.kind == AccountKind::CreditCard,
            opened: a.created_at.format("%Y-%m-%d").to_string(),
            owner: a.owner,
            account_ref: a.account_ref,
            name: a.name,
            currency: a.currency,
            status: s,
            can_freeze: s.can_become(AccountStatus::Frozen),
            can_unfreeze: s == AccountStatus::Frozen && s.can_become(AccountStatus::Active),
            can_close: s.can_become(AccountStatus::Closed),
            head: None,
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

pub(crate) fn parse_filter(raw: Option<&str>) -> Result<Option<AccountStatus>, PageError> {
    match raw {
        None | Some("") => Ok(None),
        Some(s) => s.parse().map(Some).map_err(PageError::BadRequest),
    }
}

pub(crate) fn parse_kind(raw: &str) -> Result<AccountKind, PageError> {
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
    Posted(i64),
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
        Some(Done::Posted(id)) => Some(Notice::info(
            accounts
                .iter()
                .find(|a| a.id == id)
                .map(|a| match a.kind {
                    AccountKind::CreditCard => format!(
                        "Charge posted: {} {} now owed on {}.",
                        format_amount(a.owed_minor().unwrap_or(0), &a.currency),
                        a.currency,
                        a.account_ref
                    ),
                    _ => format!(
                        "Deposit posted: {} now holds {} {}.",
                        a.account_ref,
                        format_amount(a.balance_minor.unwrap_or(0), &a.currency),
                        a.currency
                    ),
                })
                .unwrap_or_else(|| format!("Posted to account #{id}.")),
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
        rows: grouped(accounts, admin)
            .into_iter()
            .map(|(head, a)| {
                let mut r = Row::from(a);
                r.head = head;
                r
            })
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

/// An admin's list, each owner's accounts together under a heading; a user's as it is.
pub(crate) fn grouped(accounts: Vec<Account>, admin: bool) -> Vec<(Option<OwnerHead>, Account)> {
    if admin {
        owner_groups::group(accounts, "account")
    } else {
        accounts.into_iter().map(|a| (None, a)).collect()
    }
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
    posted: Option<i64>,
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
        _ => q.posted.map(Done::Posted),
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
    pub(crate) kind: String,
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

    pub(crate) fn to_new_account(&self, kind: AccountKind) -> Result<NewBankAccount, String> {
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
            let notice = Notice::error(refusal(&account, next));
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

/// Why a status change was refused, in words (the API says the same).
pub(crate) fn refusal(account: &Account, next: AccountStatus) -> String {
    if account.status == next {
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

// ---- POST /accounts/{id}/deposit and /charge ----

#[derive(Deserialize)]
struct PostingForm {
    #[serde(default)]
    amount: String,
    /// A deposit's memo, or where a card purchase was made.
    #[serde(default)]
    text: String,
    /// The list's current status tab, so we can return to it.
    #[serde(default)]
    filter: String,
}

/// Back to the list with what was posted, or the list again with why it wasn't.
async fn posted(
    ctx: &AppContext,
    id: i64,
    filter: Option<AccountStatus>,
    result: Result<Account, BrokerError>,
) -> Result<Response, PageError> {
    match result {
        Ok(_) => {
            let back = list_url(filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}posted={id}")).into_response())
        }
        Err(BrokerError::Rejected(msg)) => refused(ctx, filter, msg).await,
        Err(e) => Err(e.into()),
    }
}

async fn refused(
    ctx: &AppContext,
    filter: Option<AccountStatus>,
    msg: String,
) -> Result<Response, PageError> {
    list_page(
        ctx,
        filter,
        None,
        Some(Notice::error(capitalize(&msg))),
        FormValues::new(AccountKind::Deposit),
        None,
        false,
    )
    .await
}

async fn cash_deposit(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<PostingForm>,
) -> Result<Response, PageError> {
    let filter = parse_filter(Some(&form.filter))?;
    let amount_minor = match parse_amount(&form.amount, CURRENCY) {
        Ok(a) => a,
        Err(e) => return refused(&ctx, filter, format!("amount: {e}")).await,
    };
    let deposit = CashDeposit {
        amount_minor,
        memo: form.text.trim().to_string(),
    };
    let result = ctx.broker.cash_deposit(id, &deposit).await;
    posted(&ctx, id, filter, result).await
}

async fn card_charge(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<PostingForm>,
) -> Result<Response, PageError> {
    let filter = parse_filter(Some(&form.filter))?;
    let amount_minor = match parse_amount(&form.amount, CURRENCY) {
        Ok(a) => a,
        Err(e) => return refused(&ctx, filter, format!("amount: {e}")).await,
    };
    let charge = CardCharge {
        amount_minor,
        merchant: form.text.trim().to_string(),
    };
    let result = ctx.broker.card_charge(id, &charge).await;
    posted(&ctx, id, filter, result).await
}

// ---- GET /accounts/{id} ----

/// How many lines a statement shows.
const STATEMENT_LIMIT: i64 = 100;

#[derive(Template)]
#[template(path = "statement.html")]
struct StatementPage {
    app: &'static AppInfo,
    account: Row,
    lines: Vec<Line>,
    limit: i64,
}

/// One statement line, formatted.
struct Line {
    at: String,
    what: String,
    /// The instruction behind it, for a link.
    instruction_id: Option<i64>,
    amount: String,
    is_credit: bool,
    balance: String,
}

impl Line {
    fn new(l: StatementLine, card: bool) -> Self {
        // A card's balance reads as what's owed: shown positive.
        let balance = if card {
            format_amount((-l.balance_after_minor).max(0), &l.currency)
        } else {
            format_amount(l.balance_after_minor, &l.currency)
        };
        Self {
            at: l.at.format("%Y-%m-%d %H:%M").to_string(),
            what: l.describe(),
            instruction_id: l.instruction_id,
            is_credit: l.amount_minor > 0,
            amount: format_amount(l.amount_minor, &l.currency),
            balance,
        }
    }
}

async fn statement(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> Result<Response, PageError> {
    let (account, lines) = load_statement(&ctx, id).await?;
    let page = render(StatementPage {
        app: ctx.app,
        account,
        lines,
        limit: STATEMENT_LIMIT,
    })?;
    Ok(page.into_response())
}

/// One account and its latest lines, as the statement shows them (page and API).
async fn load_statement(ctx: &AppContext, id: i64) -> Result<(Row, Vec<Line>), PageError> {
    let account = ctx.broker.get_account(AccountFamily::Bank, id).await?;
    let lines = ctx.broker.ledger(id, STATEMENT_LIMIT).await?;
    let card = account.kind == AccountKind::CreditCard;
    Ok((
        Row::from(account),
        lines.into_iter().map(|l| Line::new(l, card)).collect(),
    ))
}

/// Under `/accounts/api`.
pub fn api_routes() -> Router<AppContext> {
    Router::new().route("/accounts/{id}", get(statement_json))
}

/// `GET /accounts/api/accounts/{id}`: an account's statement, for the frontend.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Statement {
    pub account: StatementAccount,
    /// Newest first, at most `limit`.
    pub lines: Vec<StatementEntry>,
    pub limit: i32,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct StatementAccount {
    pub account_ref: String,
    pub name: String,
    /// "Checking deposit", "Credit card".
    pub kind: String,
    /// Always masked: "XXXXXX0007".
    pub number: String,
    /// "active", "frozen" or "closed".
    pub status: String,
    /// "Balance" (a deposit) or "Owed" (a card).
    pub balance_label: String,
    /// "10,000.00".
    pub balance: String,
    pub currency: String,
    /// A deposit with payments out on their way: what it may spend; else "".
    pub available: String,
    /// A card's limit; "" for deposits.
    pub limit: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct StatementEntry {
    /// "2026-11-29 14:03".
    pub at: String,
    pub what: String,
    /// The instruction behind it.
    pub instruction_id: Option<String>,
    /// "12.50" (a credit) or "-12.50".
    pub amount: String,
    pub is_credit: bool,
    pub balance: String,
}

async fn statement_json(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> Result<Json<Statement>, ApiError> {
    let (a, lines) = load_statement(&ctx, id).await?;
    Ok(Json(Statement {
        account: StatementAccount {
            account_ref: a.account_ref,
            name: a.name,
            kind: a.kind,
            number: a.number,
            status: a.status.as_str().into(),
            balance_label: a.balance_label.into(),
            balance: a.balance,
            currency: a.currency,
            available: a.available,
            limit: a.limit,
        },
        lines: lines
            .into_iter()
            .map(|l| StatementEntry {
                at: l.at,
                what: l.what,
                instruction_id: l.instruction_id.map(|i| i.to_string()),
                amount: l.amount,
                is_credit: l.is_credit,
                balance: l.balance,
            })
            .collect(),
        limit: STATEMENT_LIMIT as i32,
    }))
}
