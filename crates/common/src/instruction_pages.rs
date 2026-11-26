//! A ready-made set of pages for one kind of payment instruction: a list with status
//! tabs, a form to create one, and Complete / Fail / Cancel for pending ones.
//!
//! The Payments and Transfers apps are each this module plus an [`InstructionPages`]
//! describing their kind and wording. For `slug = "transfers"` the routes are:
//!
//! | Method | Path                      | What                                               |
//! |--------|---------------------------|----------------------------------------------------|
//! | GET    | `/`                       | List (`?status=` tabs) + new-instruction form      |
//! | POST   | `/transfers`              | Create one, then back to the list                  |
//! | POST   | `/transfers/{id}/status`  | Complete / fail / cancel a pending one             |
//!
//! Every write ends in a redirect (Post/Redirect/Get), so refreshing the page never
//! submits a form twice. A rejected form is re-shown with the user's input and the reason.
//! An app only ever sees and changes instructions of its own kind.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;

use crate::{
    accounts::{Account, AccountStatus},
    broker::BrokerError,
    instructions::{Instruction, InstructionKind, InstructionStatus, NewInstruction},
    money,
    webapp::{AppContext, AppInfo, Notice, PageError, Tab, capitalize, render},
};

/// How many instructions the list shows (newest first).
const LIST_LIMIT: i64 = 50;
/// How many active accounts the From/To fields suggest.
const SUGGESTION_LIMIT: i64 = 200;

/// Which kind of instruction the pages manage, and how to talk about it.
pub struct InstructionPages {
    pub kind: InstructionKind,
    /// Lowercase plural, used in URLs and sentences: "transfers".
    pub slug: &'static str,
    /// "Transfer": headings, buttons and messages ("Transfer #3 created.").
    pub noun: &'static str,
    /// "Transfers": page title.
    pub plural: &'static str,
    /// Labels and examples for the form's two account fields.
    pub from_label: &'static str,
    pub from_placeholder: &'static str,
    pub to_label: &'static str,
    pub to_placeholder: &'static str,
    pub reference_placeholder: &'static str,
}

/// The routes for `pages`, to pass to [`crate::webapp::run`].
pub fn routes(pages: &'static InstructionPages) -> Router<AppContext> {
    Router::new()
        .route("/", get(move |State(ctx), Query(q)| list(pages, ctx, q)))
        .route(
            &format!("/{}", pages.slug),
            post(move |State(ctx), Form(form)| create(pages, ctx, form)),
        )
        .route(
            &format!("/{}/{{id}}/status", pages.slug),
            post(move |State(ctx), Path(id), Form(form)| change_status(pages, ctx, id, form)),
        )
}

// ---- View models: what the template shows ----

#[derive(Template)]
#[template(path = "instructions.html")]
struct ListPage {
    app: &'static AppInfo,
    pages: &'static InstructionPages,
    tabs: Vec<Tab>,
    filter: Option<InstructionStatus>,
    rows: Vec<Row>,
    limit: i64,
    notice: Option<Notice>,
    /// Values for the new-instruction form (refilled after a rejected submit).
    form: NewForm,
    form_error: Option<String>,
    /// Active accounts, suggested as you type in the From/To fields.
    accounts: Vec<Account>,
}

/// One instruction, formatted for display.
struct Row {
    id: i64,
    created: String,
    from: String,
    to: String,
    reference: String,
    amount: String,
    currency: String,
    status: InstructionStatus,
    pending: bool,
}

impl From<Instruction> for Row {
    fn from(i: Instruction) -> Self {
        Self {
            id: i.id,
            created: i.created_at.format("%Y-%m-%d %H:%M").to_string(),
            amount: money::format_amount(i.amount_minor, &i.currency),
            currency: i.currency,
            from: i.debtor_account,
            to: i.creditor_account,
            reference: i.reference,
            pending: !i.status.is_final(),
            status: i.status,
        }
    }
}

fn tabs(active: Option<InstructionStatus>) -> Vec<Tab> {
    let all = Tab {
        label: "All",
        href: "/".into(),
        active: active.is_none(),
    };
    let by_status = InstructionStatus::ALL.into_iter().map(|s| Tab {
        label: match s {
            InstructionStatus::Pending => "Pending",
            InstructionStatus::Completed => "Completed",
            InstructionStatus::Failed => "Failed",
            InstructionStatus::Cancelled => "Cancelled",
        },
        href: list_url(Some(s)),
        active: active == Some(s),
    });
    std::iter::once(all).chain(by_status).collect()
}

fn list_url(filter: Option<InstructionStatus>) -> String {
    match filter {
        Some(s) => format!("/?status={s}"),
        None => "/".into(),
    }
}

/// Fetch this kind's instructions and render the list page.
async fn list_page(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    filter: Option<InstructionStatus>,
    notice: Option<Notice>,
    form: NewForm,
    form_error: Option<String>,
) -> Result<Response, PageError> {
    let instructions = ctx
        .broker
        .list_instructions(Some(pages.kind), filter, LIST_LIMIT)
        .await?;
    // Only a convenience: if it fails, the page still works with plain text fields.
    let accounts = ctx
        .broker
        .list_accounts(Some(AccountStatus::Active), SUGGESTION_LIMIT)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("couldn't load account suggestions: {e}");
            Vec::new()
        });
    let status = if form_error.is_some() || notice.as_ref().is_some_and(|n| n.is_error) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    let page = render(ListPage {
        app: ctx.app,
        pages,
        tabs: tabs(filter),
        filter,
        rows: instructions.into_iter().map(Row::from).collect(),
        limit: LIST_LIMIT,
        notice,
        form,
        form_error,
        accounts,
    })?;
    Ok((status, page).into_response())
}

/// An empty `?status=` (or none) means "all"; anything else must be a real status.
fn parse_filter(raw: Option<&str>) -> Result<Option<InstructionStatus>, PageError> {
    match raw {
        None | Some("") => Ok(None),
        Some(s) => s.parse().map(Some).map_err(PageError::BadRequest),
    }
}

// ---- GET / ----

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
    /// Set after a create: show "<Noun> #N created."
    created: Option<i64>,
    /// Set after a status change, together with `to`.
    changed: Option<i64>,
    to: Option<String>,
}

async fn list(
    pages: &'static InstructionPages,
    ctx: AppContext,
    q: ListQuery,
) -> Result<Response, PageError> {
    let filter = parse_filter(q.status.as_deref())?;
    // Only fixed wording plus parsed numbers/statuses, so nothing in the URL is echoed raw.
    let notice = match (q.created, q.changed, q.to.as_deref().map(str::parse)) {
        (Some(id), _, _) => Some(Notice::info(format!("{} #{id} created.", pages.noun))),
        (_, Some(id), Some(Ok(status))) => {
            let status: InstructionStatus = status;
            Some(Notice::info(format!(
                "{} #{id} is now {status}.",
                pages.noun
            )))
        }
        _ => None,
    };
    list_page(pages, &ctx, filter, notice, NewForm::default(), None).await
}

// ---- POST /{slug} ----

#[derive(Deserialize)]
struct NewForm {
    #[serde(default)]
    amount: String,
    #[serde(default)]
    currency: String,
    #[serde(default)]
    debtor_account: String,
    #[serde(default)]
    creditor_account: String,
    #[serde(default)]
    reference: String,
}

impl Default for NewForm {
    fn default() -> Self {
        Self {
            amount: String::new(),
            currency: "USD".into(),
            debtor_account: String::new(),
            creditor_account: String::new(),
            reference: String::new(),
        }
    }
}

impl NewForm {
    /// Turn the form into a validated instruction, using the same rules as the Broker.
    fn to_instruction(&self, kind: InstructionKind) -> Result<NewInstruction, String> {
        let currency = self.currency.trim().to_ascii_uppercase();
        let amount_minor = money::parse_amount(&self.amount, &currency)?;
        NewInstruction {
            kind,
            amount_minor,
            currency,
            debtor_account: self.debtor_account.clone(),
            creditor_account: self.creditor_account.clone(),
            reference: self.reference.clone(),
        }
        .normalized()
    }
}

async fn create(
    pages: &'static InstructionPages,
    ctx: AppContext,
    form: NewForm,
) -> Result<Response, PageError> {
    let new = match form.to_instruction(pages.kind) {
        Ok(new) => new,
        Err(msg) => {
            return list_page(pages, &ctx, None, None, form, Some(capitalize(&msg))).await;
        }
    };
    match ctx.broker.create_instruction(&new).await {
        Ok(created) => Ok(Redirect::to(&format!("/?created={}", created.id)).into_response()),
        // Our checks passed but the Broker still refused: show its reason on the form.
        Err(BrokerError::Rejected(msg)) => {
            list_page(pages, &ctx, None, None, form, Some(capitalize(&msg))).await
        }
        Err(e) => Err(e.into()),
    }
}

// ---- POST /{slug}/{id}/status ----

#[derive(Deserialize)]
struct StatusForm {
    status: String,
    /// The list's current status tab, so we can return to it.
    #[serde(default)]
    filter: String,
}

async fn change_status(
    pages: &'static InstructionPages,
    ctx: AppContext,
    id: i64,
    form: StatusForm,
) -> Result<Response, PageError> {
    let filter = parse_filter(Some(&form.filter))?;
    let next: InstructionStatus = form.status.parse().map_err(PageError::BadRequest)?;

    // Only this app's kind: the Payments app mustn't change a transfer, and vice versa.
    let current = ctx.broker.get_instruction(id).await?;
    if current.kind != pages.kind {
        return Err(PageError::NotFound);
    }

    match ctx.broker.change_status(id, next).await {
        Ok(_) => {
            let back = list_url(filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}changed={id}&to={next}")).into_response())
        }
        // E.g. someone else already completed it: re-show the list with the reason.
        Err(BrokerError::Rejected(msg)) => {
            let latest = ctx.broker.get_instruction(id).await?;
            let notice = if latest.status.is_final() {
                Notice::error(format!(
                    "{} #{id} is already {} and can't be changed.",
                    pages.noun, latest.status
                ))
            } else {
                Notice::error(capitalize(&msg))
            };
            list_page(pages, &ctx, filter, Some(notice), NewForm::default(), None).await
        }
        Err(e) => Err(e.into()),
    }
}
