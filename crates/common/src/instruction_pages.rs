//! A ready-made set of pages for one kind of payment instruction: a list with status
//! tabs, a form to create one, and Cancel for pending ones.
//!
//! The Payments, Transfers, Disbursements and Bill payments components are each this
//! module plus an [`InstructionPages`] describing their kind, wording and which account
//! families each picker offers. For `slug = "transfers"` the routes are:
//!
//! | Method | Path                      | What                                               |
//! |--------|---------------------------|----------------------------------------------------|
//! | GET    | `/`                       | List (`?status=` tabs) + new-instruction form      |
//! | POST   | `/transfers`              | Create one, then back to the list                  |
//! | POST   | `/transfers/{id}/status`  | Cancel a pending one                               |
//!
//! Instructions are created `pending`; the Settlement app moves them to `submitted` when
//! it writes their transaction file, and records the bank's answer (completed / failed)
//! after that: the Broker only takes a bank result from the Settlement app.
//!
//! Accounts are picked from a list and sent by reference (`ACC-00001001`); the page only
//! ever shows their masked numbers.
//!
//! Every write ends in a redirect (Post/Redirect/Get), so refreshing the page never
//! submits a form twice. A rejected form is re-shown with the user's input and the reason.
//! An app only ever sees and changes instructions of its own kind.

use std::collections::HashMap;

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
    accounts::{Account, AccountFamily, AccountStatus},
    broker::BrokerError,
    instructions::{Instruction, InstructionKind, InstructionStatus, NewInstruction},
    money,
    webapp::{AppContext, AppInfo, Notice, PageError, Tab, capitalize, render},
};

/// How many instructions the list shows (newest first).
const LIST_LIMIT: i64 = 50;
/// How many accounts are loaded to label the list and fill the From/To pickers.
const ACCOUNT_LIMIT: i64 = 200;

/// Which kind of instruction the pages manage, and how to talk about it.
pub struct InstructionPages {
    pub kind: InstructionKind,
    /// Lowercase plural, used in URLs and sentences: "transfers".
    pub slug: &'static str,
    /// "Transfer": headings, buttons and messages ("Transfer #3 created.").
    pub noun: &'static str,
    /// "Transfers": page title.
    pub plural: &'static str,
    /// Labels for the form's two account pickers.
    pub from_label: &'static str,
    pub to_label: &'static str,
    pub reference_placeholder: &'static str,
    /// Which account families the From and To pickers offer.
    pub from_families: &'static [AccountFamily],
    pub to_families: &'static [AccountFamily],
}

/// The pickers of most kinds: the Bank's own accounts and external ones on either side.
pub const BANK_AND_EXTERNAL: &[AccountFamily] = &[AccountFamily::Bank, AccountFamily::External];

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
    /// Active accounts, for the From and To pickers.
    from_choices: Vec<Choice>,
    to_choices: Vec<Choice>,
}

/// One option in an account picker.
struct Choice {
    account_ref: String,
    label: String,
}

/// One side of an instruction, as shown: the reference plus what it is.
struct Party {
    account_ref: String,
    /// e.g. "Jane Doe · US bank XXXXX6789"; empty if the account isn't loaded.
    detail: String,
}

/// One instruction, formatted for display.
struct Row {
    id: i64,
    created: String,
    from: Party,
    to: Party,
    reference: String,
    amount: String,
    currency: String,
    rail: &'static str,
    status: InstructionStatus,
    can_cancel: bool,
    /// Submitted: the bank's answer is recorded in the Settlement app.
    awaiting_bank: bool,
}

impl Row {
    fn new(i: Instruction, accounts: &HashMap<&str, &Account>) -> Self {
        let party = |account_ref: String| {
            let detail = accounts
                .get(account_ref.as_str())
                .map(|a| {
                    format!(
                        "{} · {} {}",
                        a.name,
                        a.kind.label(),
                        a.details.number_masked
                    )
                })
                .unwrap_or_default();
            Party {
                account_ref,
                detail,
            }
        };
        Self {
            id: i.id,
            created: i.created_at.format("%Y-%m-%d %H:%M").to_string(),
            amount: money::format_amount(i.amount_minor, &i.currency),
            currency: i.currency,
            from: party(i.debtor_account),
            to: party(i.creditor_account),
            reference: i.reference,
            rail: i.rail.label(),
            can_cancel: i.status.can_become(InstructionStatus::Cancelled),
            awaiting_bank: i.status == InstructionStatus::Submitted,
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
            InstructionStatus::Submitted => "Submitted",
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
        Some(s) => format!("{}?status={s}", crate::webapp::base()),
        None => crate::webapp::base().into(),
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
    let (instructions, accounts) = tokio::join!(
        ctx.broker
            .list_instructions(Some(pages.kind), filter, LIST_LIMIT),
        ctx.broker.list_accounts(&[], None, ACCOUNT_LIMIT),
    );
    let instructions = instructions?;
    // Only labels and pickers: if it fails, the list still shows (with references only).
    let accounts = accounts.unwrap_or_else(|e| {
        tracing::warn!("couldn't load accounts: {e}");
        Vec::new()
    });
    let by_ref: HashMap<&str, &Account> = accounts
        .iter()
        .map(|a| (a.account_ref.as_str(), a))
        .collect();
    let choices = |families: &[AccountFamily]| {
        accounts
            .iter()
            .filter(|a| a.status == AccountStatus::Active && families.contains(&a.family()))
            .map(|a| Choice {
                account_ref: a.account_ref.clone(),
                label: a.short_label(),
            })
            .collect()
    };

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
        rows: instructions
            .into_iter()
            .map(|i| Row::new(i, &by_ref))
            .collect(),
        limit: LIST_LIMIT,
        notice,
        form,
        form_error,
        from_choices: choices(pages.from_families),
        to_choices: choices(pages.to_families),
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
    /// With `created`: it was a book transfer, completed at once.
    booked: Option<String>,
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
        (Some(id), _, _) if q.booked.is_some() => Some(Notice::info(format!(
            "{} #{id} completed: both accounts are at this Bank, so it was booked at once.",
            pages.noun
        ))),
        (Some(id), _, _) => Some(Notice::info(format!(
            "{} #{id} created. It's sent to the bank in the next transaction file.",
            pages.noun
        ))),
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
            fx_quote_id: None,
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
        Ok(created) => {
            let booked = if created.rail.is_filed() {
                ""
            } else {
                "&booked=1"
            };
            Ok(Redirect::to(&format!(
                "{}?created={}{booked}",
                crate::webapp::base(),
                created.id
            ))
            .into_response())
        }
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
    if next != InstructionStatus::Cancelled {
        return Err(PageError::BadRequest(
            "Only cancelling is done here; the bank's answer is recorded in the Settlement app."
                .into(),
        ));
    }

    // Only this app's kind: the Broker's path for it (`/v1/payments/{id}/cancel`) answers
    // 404 for a transfer, so the Payments app can't change one, and vice versa.
    match ctx.broker.cancel_instruction(pages.kind, id).await {
        Ok(_) => {
            let back = list_url(filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}changed={id}&to={next}")).into_response())
        }
        // E.g. it was cancelled elsewhere, or its file was written meanwhile: re-show the
        // list with the reason.
        Err(BrokerError::Rejected(msg)) => {
            let latest = ctx.broker.get_instruction(pages.kind, id).await?;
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
