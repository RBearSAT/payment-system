//! The Accounts pages:
//!
//! | Method | Path                     | What                                                |
//! |--------|--------------------------|-----------------------------------------------------|
//! | GET    | `/`                      | Account list (`?status=` tabs) + open-account form (`?new=card` etc. picks the kind) |
//! | POST   | `/accounts`              | Open an account, then back to the list              |
//! | POST   | `/accounts/{id}/status`  | Freeze / unfreeze / close, then back to the list    |
//!
//! Every write ends in a redirect (Post/Redirect/Get), so refreshing never resubmits a
//! form. A rejected form is re-shown with the user's input and the reason, **except**
//! the account number, IBAN or card number: those are never echoed back into a page.
//! Accounts are shown by reference with masked numbers; this app never sees a full
//! number again after sending it to the Broker.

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
    accounts::{Account, AccountKind, AccountStatus, NewAccount, NewAccountDetails, UsAccountType},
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
    /// Whether the routing directory is loaded (so US routing numbers are checked
    /// against it). `None` if the Broker couldn't say.
    directory_loaded: Option<bool>,
}

/// One account, formatted for display, with the actions its status allows.
struct Row {
    id: i64,
    account_ref: String,
    name: String,
    kind: String,
    /// Routing number, sort code or BIC, in full ("" for cards).
    bank_code: String,
    bank_code_label: &'static str,
    /// US: the bank, from the routing directory ("" if unknown).
    bank_name: String,
    /// Always masked, e.g. "XXXXX6789".
    number: String,
    currency: String,
    status: AccountStatus,
    opened: String,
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
            bank_code: a.bank_code().unwrap_or_default(),
            bank_code_label: match a.kind {
                AccountKind::UsBank => "Routing",
                AccountKind::UkBank => "Sort code",
                AccountKind::EuBank => "BIC",
                AccountKind::Card => "",
            },
            bank_name: a.details.bank_name.clone().unwrap_or_default(),
            number: a.number_display(),
            opened: a.created_at.format("%Y-%m-%d").to_string(),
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
        href: "/".into(),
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
    AccountKind::ALL
        .into_iter()
        .map(|k| Tab {
            label: k.label(),
            href: format!("/?new={k}#open"),
            active: k == active,
        })
        .collect()
}

fn list_url(filter: Option<AccountStatus>) -> String {
    match filter {
        Some(s) => format!("/?status={s}"),
        None => "/".into(),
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
    let accounts = ctx.broker.list_accounts(filter, LIST_LIMIT).await?;

    // Name the account by its reference, looked up from the list (not echoed from the URL).
    let find = |id: i64| accounts.iter().find(|a| a.id == id);
    let label = |id: i64| {
        find(id)
            .map(|a| format!("Account {}", a.account_ref))
            .unwrap_or_else(|| format!("Account #{id}"))
    };
    let notice = error.or(match done {
        Some(Done::Opened(id)) => Some(Notice::info(
            match find(id).and_then(|a| a.details.bank_name.as_deref()) {
                Some(bank) => format!("{} opened at {bank}.", label(id)),
                None => format!("{} opened.", label(id)),
            },
        )),
        Some(Done::Changed(id, s)) => Some(Notice::info(format!("{} is now {s}.", label(id)))),
        None => None,
    });

    // Only the US form needs it; a Broker hiccup here shouldn't break the page.
    let directory_loaded = if form.kind == AccountKind::UsBank {
        ctx.broker
            .routing_directory()
            .await
            .ok()
            .map(|d| d.is_loaded())
    } else {
        None
    };

    let status = if form_error.is_some() || notice.as_ref().is_some_and(|n| n.is_error) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    let page = render(AccountsPage {
        app: ctx.app,
        tabs: tabs(filter),
        filter,
        rows: accounts.into_iter().map(Row::from).collect(),
        limit: LIST_LIMIT,
        notice,
        kind_tabs: kind_tabs(form.kind),
        form_open: form_open || form_error.is_some(),
        form,
        form_error,
        directory_loaded,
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
}

async fn list(
    State(ctx): State<AppContext>,
    Query(q): Query<ListQuery>,
) -> Result<Response, PageError> {
    let filter = parse_filter(q.status.as_deref())?;
    let (kind, form_open) = match q.new.as_deref() {
        None | Some("") => (AccountKind::UsBank, false),
        Some(k) => (k.parse().map_err(PageError::BadRequest)?, true),
    };
    let done = match (q.opened, q.changed, q.to.as_deref().map(str::parse)) {
        (Some(id), _, _) => Some(Done::Opened(id)),
        (_, Some(id), Some(Ok(status))) => Some(Done::Changed(id, status)),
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
    exp_month: String,
    #[serde(default)]
    exp_year: String,
    #[serde(default)]
    account_number: Sensitive,
    #[serde(default)]
    iban: Sensitive,
    #[serde(default)]
    card_number: Sensitive,
}

/// What the form shows: never the account number, IBAN or card number.
pub struct FormValues {
    kind: AccountKind,
    name: String,
    currency: String,
    routing_number: String,
    account_type: String,
    sort_code: String,
    bic: String,
    exp_month: String,
    exp_year: String,
}

impl FormValues {
    fn new(kind: AccountKind) -> Self {
        Self {
            kind,
            name: String::new(),
            currency: kind.fixed_currency().unwrap_or("USD").into(),
            routing_number: String::new(),
            account_type: UsAccountType::Checking.as_str().into(),
            sort_code: String::new(),
            bic: String::new(),
            exp_month: String::new(),
            exp_year: String::new(),
        }
    }

    /// The currency is fixed for bank accounts (shown, not typed).
    fn fixed_currency(&self) -> Option<&'static str> {
        self.kind.fixed_currency()
    }

    fn number_label(&self) -> &'static str {
        self.kind.number_label()
    }
}

impl OpenForm {
    fn values(&self, kind: AccountKind) -> FormValues {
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
            exp_month: self.exp_month.clone(),
            exp_year: self.exp_year.clone(),
        }
    }

    fn to_new_account(&self, kind: AccountKind) -> Result<NewAccount, String> {
        let details = match kind {
            AccountKind::UsBank => NewAccountDetails::UsBank {
                routing_number: self.routing_number.clone(),
                account_number: self.account_number.clone(),
                account_type: self.account_type.parse()?,
            },
            AccountKind::UkBank => NewAccountDetails::UkBank {
                sort_code: self.sort_code.clone(),
                account_number: self.account_number.clone(),
            },
            AccountKind::EuBank => NewAccountDetails::EuBank {
                iban: self.iban.clone(),
                bic: self.bic.clone(),
            },
            AccountKind::Card => NewAccountDetails::Card {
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
        Ok(NewAccount {
            name: self.name.clone(),
            currency: self.currency.clone(),
            details,
        })
    }
}

async fn create(
    State(ctx): State<AppContext>,
    Form(form): Form<OpenForm>,
) -> Result<Response, PageError> {
    let kind: AccountKind = form.kind.parse().map_err(PageError::BadRequest)?;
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
    if let Err(msg) = new.clone().validate(Utc::now().date_naive()) {
        return rejected(msg).await;
    }
    match ctx.broker.create_account(&new).await {
        Ok(account) => Ok(Redirect::to(&format!("/?opened={}", account.id)).into_response()),
        // E.g. it's already open: show the reason on the form.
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

    match ctx.broker.change_account_status(id, next).await {
        Ok(_) => {
            let back = list_url(filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}changed={id}&to={next}")).into_response())
        }
        // E.g. it was closed in the meantime: re-show the list with the reason.
        Err(BrokerError::Rejected(_)) => {
            let account = ctx.broker.get_account(id).await?;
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
                FormValues::new(AccountKind::UsBank),
                None,
                false,
            )
            .await
        }
        Err(e) => Err(e.into()),
    }
}
