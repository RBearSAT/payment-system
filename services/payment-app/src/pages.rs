//! The Payments pages:
//!
//! | Method | Path                     | What                                          |
//! |--------|--------------------------|-----------------------------------------------|
//! | GET    | `/`                      | Payment list (`?status=` tabs) + new-payment form |
//! | POST   | `/payments`              | Create a payment, then back to the list       |
//! | POST   | `/payments/{id}/status`  | Complete / fail / cancel a pending payment    |
//!
//! Every write ends in a redirect (Post/Redirect/Get), so refreshing the page never
//! submits a form twice. A rejected form is re-shown with the user's input and the reason.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use common::{
    broker::BrokerError,
    instructions::{Instruction, InstructionKind, InstructionStatus, NewInstruction},
    money,
    webapp::{AppContext, AppInfo, Notice, PageError, render},
};
use serde::Deserialize;

/// How many payments the list shows (newest first).
const LIST_LIMIT: i64 = 50;

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/", get(list))
        .route("/payments", post(create))
        .route("/payments/{id}/status", post(change_status))
}

// ---- View models: what the template shows ----

#[derive(Template)]
#[template(path = "payments.html")]
struct PaymentsPage {
    app: &'static AppInfo,
    tabs: Vec<Tab>,
    filter: Option<InstructionStatus>,
    payments: Vec<PaymentRow>,
    limit: i64,
    notice: Option<Notice>,
    /// Values for the new-payment form (refilled after a rejected submit).
    form: PaymentForm,
    form_error: Option<String>,
}

struct Tab {
    label: &'static str,
    href: String,
    active: bool,
}

/// One payment, formatted for display.
struct PaymentRow {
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

impl From<Instruction> for PaymentRow {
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

/// Fetch the payments and render the list page.
async fn list_page(
    ctx: &AppContext,
    filter: Option<InstructionStatus>,
    notice: Option<Notice>,
    form: PaymentForm,
    form_error: Option<String>,
) -> Result<Response, PageError> {
    let payments = ctx
        .broker
        .list_instructions(Some(InstructionKind::Payment), filter, LIST_LIMIT)
        .await?;
    let status = if form_error.is_some() || notice.as_ref().is_some_and(|n| n.is_error) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    let page = render(PaymentsPage {
        app: ctx.app,
        tabs: tabs(filter),
        filter,
        payments: payments.into_iter().map(PaymentRow::from).collect(),
        limit: LIST_LIMIT,
        notice,
        form,
        form_error,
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
    /// Set after a create: show "Payment #N created."
    created: Option<i64>,
    /// Set after a status change, together with `to`.
    changed: Option<i64>,
    to: Option<String>,
}

async fn list(
    State(ctx): State<AppContext>,
    Query(q): Query<ListQuery>,
) -> Result<Response, PageError> {
    let filter = parse_filter(q.status.as_deref())?;
    // Only fixed wording plus parsed numbers/statuses, so nothing in the URL is echoed raw.
    let notice = match (q.created, q.changed, q.to.as_deref().map(str::parse)) {
        (Some(id), _, _) => Some(Notice::info(format!("Payment #{id} created."))),
        (_, Some(id), Some(Ok(status))) => {
            let status: InstructionStatus = status;
            Some(Notice::info(format!("Payment #{id} is now {status}.")))
        }
        _ => None,
    };
    list_page(&ctx, filter, notice, PaymentForm::default(), None).await
}

// ---- POST /payments ----

#[derive(Deserialize)]
pub struct PaymentForm {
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

impl Default for PaymentForm {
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

impl PaymentForm {
    /// Turn the form into a validated instruction, using the same rules as the Broker.
    fn to_instruction(&self) -> Result<NewInstruction, String> {
        let currency = self.currency.trim().to_ascii_uppercase();
        let amount_minor = money::parse_amount(&self.amount, &currency)?;
        NewInstruction {
            kind: InstructionKind::Payment,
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
    State(ctx): State<AppContext>,
    Form(form): Form<PaymentForm>,
) -> Result<Response, PageError> {
    let new = match form.to_instruction() {
        Ok(new) => new,
        Err(msg) => return list_page(&ctx, None, None, form, Some(capitalize(&msg))).await,
    };
    match ctx.broker.create_instruction(&new).await {
        Ok(payment) => Ok(Redirect::to(&format!("/?created={}", payment.id)).into_response()),
        // Our checks passed but the Broker still refused: show its reason on the form.
        Err(BrokerError::Rejected(msg)) => {
            list_page(&ctx, None, None, form, Some(capitalize(&msg))).await
        }
        Err(e) => Err(e.into()),
    }
}

// ---- POST /payments/{id}/status ----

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
    let next: InstructionStatus = form.status.parse().map_err(PageError::BadRequest)?;

    // Make sure it's a payment: this app shouldn't change transfers or disbursements.
    let current = ctx.broker.get_instruction(id).await?;
    if current.kind != InstructionKind::Payment {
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
                    "Payment #{id} is already {} and can't be changed.",
                    latest.status
                ))
            } else {
                Notice::error(capitalize(&msg))
            };
            list_page(&ctx, filter, Some(notice), PaymentForm::default(), None).await
        }
        Err(e) => Err(e.into()),
    }
}

/// The Broker's messages are lowercase ("amount must be…"); start sentences with a capital.
fn capitalize(msg: &str) -> String {
    let mut chars = msg.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
