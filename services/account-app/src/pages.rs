//! The Accounts pages:
//!
//! | Method | Path                     | What                                                |
//! |--------|--------------------------|-----------------------------------------------------|
//! | GET    | `/`                      | Account list (`?status=` tabs) + open-account form  |
//! | POST   | `/accounts`              | Open an account, then back to the list              |
//! | POST   | `/accounts/{id}/status`  | Freeze / unfreeze / close, then back to the list    |
//!
//! Every write ends in a redirect (Post/Redirect/Get), so refreshing never resubmits a
//! form. A rejected form is re-shown with the user's input and the reason.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use common::{
    accounts::{Account, AccountStatus, NewAccount},
    broker::BrokerError,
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
    form: AccountForm,
    form_error: Option<String>,
}

/// One account, formatted for display, with the actions its status allows.
struct Row {
    id: i64,
    number: String,
    name: String,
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
            opened: a.created_at.format("%Y-%m-%d").to_string(),
            number: a.number,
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
    form: AccountForm,
    form_error: Option<String>,
) -> Result<Response, PageError> {
    let accounts = ctx.broker.list_accounts(filter, LIST_LIMIT).await?;

    // Name the account by its number, looked up from the list (not echoed from the URL).
    let label = |id: i64| {
        accounts
            .iter()
            .find(|a| a.id == id)
            .map(|a| format!("Account {}", a.number))
            .unwrap_or_else(|| format!("Account #{id}"))
    };
    let notice = error.or(match done {
        Some(Done::Opened(id)) => Some(Notice::info(format!("{} opened.", label(id)))),
        Some(Done::Changed(id, s)) => Some(Notice::info(format!("{} is now {s}.", label(id)))),
        None => None,
    });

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
        form,
        form_error,
    })?;
    Ok((status, page).into_response())
}

// ---- GET / ----

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
    opened: Option<i64>,
    changed: Option<i64>,
    to: Option<String>,
}

async fn list(
    State(ctx): State<AppContext>,
    Query(q): Query<ListQuery>,
) -> Result<Response, PageError> {
    let filter = parse_filter(q.status.as_deref())?;
    let done = match (q.opened, q.changed, q.to.as_deref().map(str::parse)) {
        (Some(id), _, _) => Some(Done::Opened(id)),
        (_, Some(id), Some(Ok(status))) => Some(Done::Changed(id, status)),
        _ => None,
    };
    list_page(&ctx, filter, done, None, AccountForm::default(), None).await
}

// ---- POST /accounts ----

#[derive(Deserialize)]
pub struct AccountForm {
    #[serde(default)]
    number: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    currency: String,
}

impl Default for AccountForm {
    fn default() -> Self {
        Self {
            number: String::new(),
            name: String::new(),
            currency: "USD".into(),
        }
    }
}

async fn create(
    State(ctx): State<AppContext>,
    Form(form): Form<AccountForm>,
) -> Result<Response, PageError> {
    let new = NewAccount {
        number: form.number.clone(),
        name: form.name.clone(),
        currency: form.currency.clone(),
    }
    .normalized();
    let new = match new {
        Ok(new) => new,
        Err(msg) => return list_page(&ctx, None, None, None, form, Some(capitalize(&msg))).await,
    };
    match ctx.broker.create_account(&new).await {
        Ok(account) => Ok(Redirect::to(&format!("/?opened={}", account.id)).into_response()),
        // E.g. the number is already taken: show the reason on the form.
        Err(BrokerError::Rejected(msg)) => {
            list_page(&ctx, None, None, None, form, Some(capitalize(&msg))).await
        }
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
                format!("Account {} is already {}.", account.number, account.status)
            } else {
                format!(
                    "Account {} is {} and can't be {}.",
                    account.number,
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
                AccountForm::default(),
                None,
            )
            .await
        }
        Err(e) => Err(e.into()),
    }
}
