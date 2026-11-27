//! The External accounts pages:
//!
//! | Method | Path                     | What                                                |
//! |--------|--------------------------|-----------------------------------------------------|
//! | GET    | `/`                      | Funding tab: EXT- accounts (`?status=` tabs) + open-account form (`?new=card` etc. picks the kind) |
//! | POST   | `/accounts`              | Open an external account, then back to the list     |
//! | POST   | `/accounts/{id}/status`  | Freeze / unfreeze / close, then back to the list (admins) |
//! | POST   | `/accounts/{id}/owner`   | Give it to someone else (admins)                    |
//! | GET    | `/billers`               | Billers tab: BIL- accounts + add-biller form        |
//! | POST   | `/billers`               | Add a biller, then back to the list                 |
//! | POST   | `/billers/{id}/status`   | Freeze / unfreeze / close a biller (admins)         |
//! | POST   | `/billers/{id}/owner`    | Give a biller to someone else (admins)              |
//!
//! Everyone sees only their own accounts and billers, and adds them for themselves; an
//! admin sees them all, with their owners, and may add one for someone else, freeze,
//! close or give one away. The Broker enforces that; the page only offers what's allowed.
//!
//! Every write ends in a redirect (Post/Redirect/Get), so refreshing never resubmits a
//! form. A rejected form is re-shown with the user's input and the reason, **except**
//! the account number, IBAN, card number or customer number: those are never echoed
//! back into a page. Accounts are shown by reference with masked numbers; this app
//! never sees a full number again after sending it to the Broker.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::Utc;
use common::{
    accounts::{
        Account, AccountFamily, AccountKind, AccountStatus, ForeignScheme, NewAccountDetails,
        NewBillingAccount, NewExternalAccount, UsAccountType, WIRE_CURRENCIES,
    },
    bank_identity::BankIdentity,
    broker::BrokerError,
    sensitive::Sensitive,
    webapp::{AppContext, AppInfo, Notice, PageError, Tab, capitalize, render},
};
use serde::Deserialize;

/// How many accounts the list shows (newest first).
const LIST_LIMIT: i64 = 50;

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/", get(list))
        .route("/accounts", post(create))
        .route("/accounts/{id}/status", post(change_status))
        .route("/accounts/{id}/owner", post(change_owner))
        .route("/billers", get(list_billers).post(create_biller))
        .route("/billers/{id}/status", post(change_biller_status))
        .route("/billers/{id}/owner", post(change_biller_owner))
}

/// The kinds the open-account form offers. UK, EU and other foreign accounts are all
/// `foreign_bank` once opened; the form needs different fields for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    UsBank,
    UkBank,
    EuBank,
    OtherBank,
    Card,
}

impl FormKind {
    const ALL: [Self; 5] = [
        Self::UsBank,
        Self::UkBank,
        Self::EuBank,
        Self::OtherBank,
        Self::Card,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::UsBank => "us_bank",
            Self::UkBank => "uk_bank",
            Self::EuBank => "eu_bank",
            Self::OtherBank => "other_bank",
            Self::Card => "card",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::UsBank => "US bank",
            Self::UkBank => "UK bank",
            Self::EuBank => "EU bank (SEPA)",
            Self::OtherBank => "Other country",
            Self::Card => "Card",
        }
    }

    fn fixed_currency(self) -> Option<&'static str> {
        match self {
            Self::UsBank => Some("USD"),
            Self::UkBank => Some("GBP"),
            Self::EuBank => Some("EUR"),
            Self::OtherBank | Self::Card => None,
        }
    }

    fn number_label(self) -> &'static str {
        match self {
            Self::UsBank | Self::UkBank | Self::OtherBank => "Account number",
            Self::EuBank => "IBAN",
            Self::Card => "Card number",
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

// ---- View models ----

#[derive(Template)]
#[template(path = "funding.html")]
struct FundingPage {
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
    wire_currencies: &'static [&'static str],
    /// An admin: show owners, the owner field and the admin's actions.
    admin: bool,
}

#[derive(Template)]
#[template(path = "billers.html")]
struct BillersPage {
    app: &'static AppInfo,
    tabs: Vec<Tab>,
    filter: Option<AccountStatus>,
    rows: Vec<Row>,
    limit: i64,
    notice: Option<Notice>,
    form: BillerValues,
    form_error: Option<String>,
    form_open: bool,
    /// Active US bank accounts a biller can be paid into.
    payees: Vec<(String, String)>,
    admin: bool,
}

/// One account, formatted for display, with the actions its status allows.
struct Row {
    id: i64,
    account_ref: String,
    name: String,
    kind: String,
    /// Routing number, sort code or BIC, in full ("" for cards and billers).
    bank_code: String,
    bank_code_label: &'static str,
    /// Always masked, e.g. "XXXXX6789".
    number: String,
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
        Self {
            id: a.id,
            kind: a.kind_label(),
            // A biller's "bank code" is the bank account it's paid into.
            bank_code: match a.kind {
                AccountKind::Biller => a.details.linked_account.clone().unwrap_or_default(),
                _ => a.bank_code().unwrap_or_default(),
            },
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

fn kind_tabs(active: FormKind) -> Vec<Tab> {
    FormKind::ALL
        .into_iter()
        .map(|k| Tab {
            label: k.label(),
            href: format!("{}?new={k}#open", common::webapp::base()),
            active: k == active,
        })
        .collect()
}

fn funding_url() -> String {
    common::webapp::base().into()
}

fn billers_url() -> String {
    format!("{}/billers", common::webapp::base())
}

fn with_filter(base: String, filter: Option<AccountStatus>) -> String {
    match filter {
        Some(s) => format!("{base}?status={s}"),
        None => base,
    }
}

fn parse_filter(raw: Option<&str>) -> Result<Option<AccountStatus>, PageError> {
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

/// The rows a person may act on: only admins freeze or close, so a user's page offers
/// neither.
fn rows(accounts: Vec<Account>, admin: bool) -> Vec<Row> {
    accounts
        .into_iter()
        .map(Row::from)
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

fn notice_for(accounts: &[Account], done: Option<Done>, error: Option<Notice>) -> Option<Notice> {
    // Name the account by its reference, looked up from the list (not echoed from the URL).
    let label = |id: i64| {
        accounts
            .iter()
            .find(|a| a.id == id)
            .map(|a| format!("Account {}", a.account_ref))
            .unwrap_or_else(|| format!("Account #{id}"))
    };
    error.or(match done {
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
    })
}

fn page_status(form_error: &Option<String>, notice: &Option<Notice>) -> StatusCode {
    if form_error.is_some() || notice.as_ref().is_some_and(|n| n.is_error) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    }
}

async fn funding_page(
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
        .list_accounts(&[AccountFamily::External], filter, LIST_LIMIT)
        .await?;
    let notice = notice_for(&accounts, done, error);
    let status = page_status(&form_error, &notice);
    let admin = common::users::acting_is_admin();
    let page = render(FundingPage {
        app: ctx.app,
        tabs: tabs(common::webapp::base(), filter),
        filter,
        rows: rows(accounts, admin),
        limit: LIST_LIMIT,
        notice,
        kind_tabs: kind_tabs(form.kind),
        form_open: form_open || form_error.is_some(),
        form,
        form_error,
        wire_currencies: &WIRE_CURRENCIES,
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

fn done_from(q: &ListQuery) -> Option<Done> {
    match (q.opened, q.changed, q.to.as_deref().map(str::parse), q.given) {
        (Some(id), _, _, _) => Some(Done::Opened(id)),
        (_, Some(id), Some(Ok(status)), _) => Some(Done::Changed(id, status)),
        (_, _, _, Some(id)) => Some(Done::GivenTo(id)),
        _ => None,
    }
}

async fn list(
    State(ctx): State<AppContext>,
    Query(q): Query<ListQuery>,
) -> Result<Response, PageError> {
    let filter = parse_filter(q.status.as_deref())?;
    let (kind, form_open) = match q.new.as_deref() {
        None | Some("") => (FormKind::UsBank, false),
        Some(k) => (k.parse().map_err(PageError::BadRequest)?, true),
    };
    let done = done_from(&q);
    funding_page(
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

/// The open-account form as posted. The sensitive fields are [`Sensitive`], so they
/// can't be logged by accident, and they aren't part of [`FormValues`], so they can't be
/// shown again.
#[derive(Deserialize)]
pub struct OpenForm {
    #[serde(default)]
    kind: String,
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
    exp_month: String,
    #[serde(default)]
    exp_year: String,
    #[serde(default)]
    account_number: Sensitive,
    #[serde(default)]
    iban: Sensitive,
    #[serde(default)]
    card_number: Sensitive,
    /// Admins only: whose account it is (blank: the admin's own).
    #[serde(default)]
    owner: String,
}

/// What the form shows: never the account number, IBAN or card number.
pub struct FormValues {
    kind: FormKind,
    name: String,
    currency: String,
    routing_number: String,
    account_type: String,
    sort_code: String,
    bic: String,
    country: String,
    exp_month: String,
    exp_year: String,
    owner: String,
}

impl FormValues {
    fn new(kind: FormKind) -> Self {
        Self {
            kind,
            name: String::new(),
            currency: kind
                .fixed_currency()
                .unwrap_or(if kind == FormKind::OtherBank {
                    "CAD"
                } else {
                    "USD"
                })
                .into(),
            routing_number: String::new(),
            account_type: UsAccountType::Checking.as_str().into(),
            sort_code: String::new(),
            bic: String::new(),
            country: String::new(),
            exp_month: String::new(),
            exp_year: String::new(),
            owner: String::new(),
        }
    }

    /// The currency is fixed for UK, EU and US bank accounts (shown, not typed).
    fn fixed_currency(&self) -> Option<&'static str> {
        self.kind.fixed_currency()
    }

    fn number_label(&self) -> &'static str {
        self.kind.number_label()
    }
}

impl OpenForm {
    fn values(&self, kind: FormKind) -> FormValues {
        FormValues {
            kind,
            name: self.name.clone(),
            currency: kind
                .fixed_currency()
                .map(str::to_string)
                .unwrap_or_else(|| self.currency.clone()),
            routing_number: self.routing_number.clone(),
            account_type: self.account_type.clone(),
            sort_code: self.sort_code.clone(),
            bic: self.bic.clone(),
            country: self.country.clone(),
            exp_month: self.exp_month.clone(),
            exp_year: self.exp_year.clone(),
            owner: self.owner.clone(),
        }
    }

    fn to_new_account(&self, kind: FormKind) -> Result<NewExternalAccount, String> {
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
            FormKind::Card => NewAccountDetails::Card {
                card_number: self.card_number.clone(),
                exp_month: self
                    .exp_month
                    .trim()
                    .parse()
                    .map_err(|_| "expiry month must be a number from 1 to 12")?,
                exp_year: self
                    .exp_year
                    .trim()
                    .parse()
                    .map_err(|_| "expiry year must have 4 digits, e.g. 2030")?,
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

async fn create(
    State(ctx): State<AppContext>,
    Form(form): Form<OpenForm>,
) -> Result<Response, PageError> {
    let kind: FormKind = form.kind.parse().map_err(PageError::BadRequest)?;
    let rejected = |msg: String| {
        let values = form.values(kind);
        let ctx = ctx.clone();
        async move { funding_page(&ctx, None, None, None, values, Some(capitalize(&msg)), true).await }
    };

    let new = match form.to_new_account(kind) {
        Ok(new) => new,
        Err(msg) => return rejected(msg).await,
    };
    // Same rules as the Broker, so most mistakes are caught before anything is sent.
    // (The Broker has the last word on the Bank's own routing number and BIN.)
    let bank = BankIdentity::from_env().unwrap_or_default();
    if let Err(msg) = new.clone().validate(Utc::now().date_naive(), &bank) {
        return rejected(msg).await;
    }
    match ctx.broker.create_external_account(&new).await {
        Ok(account) => {
            Ok(
                Redirect::to(&format!("{}?opened={}", common::webapp::base(), account.id))
                    .into_response(),
            )
        }
        // E.g. it's already open: show the reason on the form.
        Err(BrokerError::Rejected(msg)) => rejected(msg).await,
        Err(e) => Err(e.into()),
    }
}

// ---- Status changes (both tabs) ----

#[derive(Deserialize)]
struct StatusForm {
    status: String,
    /// The list's current status tab, so we can return to it.
    #[serde(default)]
    filter: String,
}

/// Why a status change was refused, in words.
fn refusal(account: &Account, next: AccountStatus) -> Notice {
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
            }
        )
    })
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
        .change_account_status(AccountFamily::External, id, next)
        .await
    {
        Ok(_) => {
            let back = with_filter(funding_url(), filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}changed={id}&to={next}")).into_response())
        }
        // E.g. it was closed in the meantime: re-show the list with the reason.
        Err(BrokerError::Rejected(_)) => {
            let account = ctx.broker.get_account(AccountFamily::External, id).await?;
            funding_page(
                &ctx,
                filter,
                None,
                Some(refusal(&account, next)),
                FormValues::new(FormKind::UsBank),
                None,
                false,
            )
            .await
        }
        Err(e) => Err(e.into()),
    }
}

// ---- Billers ----

#[derive(Deserialize)]
pub struct BillerForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    linked_account: String,
    #[serde(default)]
    customer_number: Sensitive,
    /// Admins only: whose biller it is (blank: the admin's own).
    #[serde(default)]
    owner: String,
}

/// What the biller form shows again: never the customer number.
#[derive(Default)]
pub struct BillerValues {
    name: String,
    linked_account: String,
    owner: String,
}

/// An owner typed into a form: blank means the person signed in.
fn owner_field(raw: &str) -> Option<String> {
    let owner = raw.trim();
    (!owner.is_empty()).then(|| owner.to_string())
}

async fn billers_page(
    ctx: &AppContext,
    filter: Option<AccountStatus>,
    done: Option<Done>,
    error: Option<Notice>,
    form: BillerValues,
    form_error: Option<String>,
    form_open: bool,
) -> Result<Response, PageError> {
    let (billers, external) = tokio::join!(
        ctx.broker
            .list_accounts(&[AccountFamily::Billing], filter, LIST_LIMIT),
        ctx.broker
            .list_accounts(&[AccountFamily::External], Some(AccountStatus::Active), 200),
    );
    let billers = billers?;
    let payees = external?
        .into_iter()
        .filter(|a| a.kind == AccountKind::UsBank)
        .map(|a| (a.account_ref.clone(), a.short_label()))
        .collect();
    let notice = notice_for(&billers, done, error);
    let status = page_status(&form_error, &notice);
    let admin = common::users::acting_is_admin();
    let page = render(BillersPage {
        app: ctx.app,
        tabs: tabs(&billers_url(), filter),
        filter,
        rows: rows(billers, admin),
        limit: LIST_LIMIT,
        notice,
        form_open: form_open || form_error.is_some(),
        form,
        form_error,
        payees,
        admin,
    })?;
    Ok((status, page).into_response())
}

async fn list_billers(
    State(ctx): State<AppContext>,
    Query(q): Query<ListQuery>,
) -> Result<Response, PageError> {
    let filter = parse_filter(q.status.as_deref())?;
    let done = done_from(&q);
    let open = q.new.is_some();
    billers_page(
        &ctx,
        filter,
        done,
        None,
        BillerValues::default(),
        None,
        open,
    )
    .await
}

async fn create_biller(
    State(ctx): State<AppContext>,
    Form(form): Form<BillerForm>,
) -> Result<Response, PageError> {
    let values = BillerValues {
        name: form.name.clone(),
        linked_account: form.linked_account.clone(),
        owner: form.owner.clone(),
    };
    let new = NewBillingAccount {
        name: form.name,
        linked_account: form.linked_account,
        customer_number: form.customer_number,
        owner: owner_field(&form.owner),
    };
    if let Err(msg) = new.clone().validate() {
        return billers_page(&ctx, None, None, None, values, Some(capitalize(&msg)), true).await;
    }
    match ctx.broker.create_billing_account(&new).await {
        Ok(account) => {
            Ok(Redirect::to(&format!("{}?opened={}", billers_url(), account.id)).into_response())
        }
        Err(BrokerError::Rejected(msg)) => {
            billers_page(&ctx, None, None, None, values, Some(capitalize(&msg)), true).await
        }
        Err(e) => Err(e.into()),
    }
}

async fn change_biller_status(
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
            let back = with_filter(billers_url(), filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}changed={id}&to={next}")).into_response())
        }
        Err(BrokerError::Rejected(_)) => {
            let account = ctx.broker.get_account(AccountFamily::Billing, id).await?;
            billers_page(
                &ctx,
                filter,
                None,
                Some(refusal(&account, next)),
                BillerValues::default(),
                None,
                false,
            )
            .await
        }
        Err(e) => Err(e.into()),
    }
}

// ---- POST /accounts/{id}/owner, /billers/{id}/owner ----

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
    give(&ctx, AccountFamily::External, id, form).await
}

async fn change_biller_owner(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<OwnerForm>,
) -> Result<Response, PageError> {
    give(&ctx, AccountFamily::Billing, id, form).await
}

/// Give account `id` of `family` to the owner in the form, then back to its list.
async fn give(
    ctx: &AppContext,
    family: AccountFamily,
    id: i64,
    form: OwnerForm,
) -> Result<Response, PageError> {
    let filter = parse_filter(Some(&form.filter))?;
    let base = match family {
        AccountFamily::Billing => billers_url(),
        _ => funding_url(),
    };
    match ctx
        .broker
        .change_account_owner(family, id, form.owner.trim())
        .await
    {
        Ok(_) => {
            let back = with_filter(base, filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}given={id}")).into_response())
        }
        Err(BrokerError::Rejected(msg)) => {
            let notice = Some(Notice::error(capitalize(&msg)));
            match family {
                AccountFamily::Billing => {
                    billers_page(ctx, filter, None, notice, BillerValues::default(), None, false)
                        .await
                }
                _ => {
                    funding_page(
                        ctx,
                        filter,
                        None,
                        notice,
                        FormValues::new(FormKind::UsBank),
                        None,
                        false,
                    )
                    .await
                }
            }
        }
        Err(e) => Err(e.into()),
    }
}
