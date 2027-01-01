//! The JSON API behind the React frontend's instructions page, for any app built on
//! [`instruction_pages`]: Funds Transfer, Disbursements and Bill Payment. Under the
//! app's `/api` (for `slug = "transfers"`):
//!
//! | Method | Path                     | What                                                 |
//! |--------|--------------------------|------------------------------------------------------|
//! | GET    | `/transfers?status=`     | The list, the pickers and the page's words ([`Instructions`]) |
//! | POST   | `/transfers`             | Create one (the form's fields) → [`InstructionStep`]  |
//! | POST   | `/transfers/confirm`     | Pay abroad at a quote (its hidden fields) → [`InstructionStep`] |
//! | POST   | `/transfers/{id}/cancel` | Cancel a pending one → `Done`                         |
//! | POST   | `/transfers/{id}/change` | A new amount or date (`{amount, payment_date}`) → `Done` |
//!
//! The page makes each form's idempotency key (a UUID), and keeps it through a refusal
//! or a quote, so the same form sent twice makes one instruction. A create or a confirm
//! without a usable key is refused: the server does not invent one. A refusal is a 400
//! saying why (the form keeps what was typed). Starting too many in a minute is a 429
//! ([`crate::pace`]). The rules and words are [`instruction_pages`]' step functions.

use std::{sync::LazyLock, time::Instant};

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::Method,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{
    dates,
    fx::Quote,
    instruction_pages::{
        self as ip, ConfirmForm, Confirmed, InstructionPages, LIST_LIMIT, NewForm, Step,
    },
    instructions::{Instruction, InstructionStatus},
    pace::{self, Pace},
    users,
    webapi::{ApiError, Done, HeaderLink},
    webapp::{self, AppContext, PageError, capitalize},
};

static PACE: LazyLock<Pace> = LazyLock::new(Pace::from_env);

pub fn routes(pages: &'static InstructionPages) -> Router<AppContext> {
    Router::new()
        .route(
            &format!("/{}", pages.slug),
            get(move |State(ctx), Query(q)| list(pages, ctx, q))
                .post(move |State(ctx), Json(form)| create(pages, ctx, form)),
        )
        .route(
            &format!("/{}/confirm", pages.slug),
            post(move |State(ctx), Json(form)| confirm(pages, ctx, form)),
        )
        .route(
            &format!("/{}/{{id}}/cancel", pages.slug),
            post(move |State(ctx), Path(id)| cancel(pages, ctx, id)),
        )
        .route(
            &format!("/{}/{{id}}/change", pages.slug),
            post(move |State(ctx), Path(id), Json(form)| change(pages, ctx, id, form)),
        )
        .layer(middleware::from_fn(pace_creates))
}

/// A create or a confirm. Cancelling or changing one is not limited.
///
/// This runs inside the API router, nested at `{base}/api`, so the path is what remains
/// (`/transfers`, `/transfers/confirm`). The public path is accepted too.
fn creates_money(path: &str) -> bool {
    let rest = path
        .split_once("/api/")
        .map(|(_, rest)| rest)
        .unwrap_or_else(|| path.trim_start_matches('/'));
    let mut parts = rest.split('/');
    let Some(slug) = parts.next().filter(|s| !s.is_empty()) else {
        return false;
    };
    if !matches!(slug, "transfers" | "disbursements" | "bill-payments") {
        return false;
    }
    match parts.next() {
        None => true,
        Some("confirm") => parts.next().is_none(),
        Some(_) => false,
    }
}

/// Count a create or a confirm, and refuse it once this sign-in or address has started
/// too many in a minute. The session check has already run: a missing sign-in is refused.
async fn pace_creates(request: Request, next: Next) -> Response {
    if request.method() != Method::POST || !creates_money(request.uri().path()) {
        return next.run(request).await;
    }
    let Some(user) = users::acting_user() else {
        return ApiError::SignIn.into_response();
    };
    let address = webapp::client_address(&request, pace::behind_proxy()).map(|ip| ip.to_string());
    match PACE.allow(&user, address.as_deref(), Instant::now()) {
        Ok(()) => next.run(request).await,
        Err(_) => {
            tracing::warn!(user = %user, "refused: too many payments started");
            ApiError::Page(PageError::TooFast(
                "too many payments were started. Wait a minute and try again".into(),
            ))
            .into_response()
        }
    }
}

/// `GET /api/{slug}`: what the page shows, and how it talks about them.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Instructions {
    /// "transfers": the API path, and in sentences ("No transfers yet.").
    pub slug: String,
    /// "Transfer", "Transfers".
    pub noun: String,
    pub plural: String,
    /// Payments and transfers together: the list shows each one's kind.
    pub mixed: bool,
    pub from_label: String,
    pub to_label: String,
    pub reference_placeholder: String,
    /// Where to add an account the To picker could offer.
    pub add_account: Option<HeaderLink>,
    /// Fixed text from the app's code, never user input. Plain text, not HTML: a link is
    /// written `[label](/path)` (see `instruction_pages::note_is_plain`).
    pub form_note: String,
    pub filter: Option<String>,
    pub rows: Vec<InstructionRow>,
    pub limit: i32,
    pub from_choices: Vec<AccountChoice>,
    pub to_choices: Vec<AccountChoice>,
    /// The payment date picker's bounds ("2026-12-01"): the earliest for a payment made
    /// now (the next weekday), the earliest by check (5 weekdays), and the latest (a
    /// year). Weekdays only (see `dates`).
    pub earliest: String,
    pub earliest_check: String,
    pub latest: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct AccountChoice {
    pub account_ref: String,
    /// Masked: "Bob checking · XXXXXX0007", and a fee for one abroad.
    pub label: String,
    /// Paid by check: dated `earliest_check` at the earliest.
    pub by_check: bool,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct InstructionParty {
    pub account_ref: String,
    /// "Bob · Checking deposit XXXXXX0007", or "" when it isn't one the viewer sees.
    pub detail: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct InstructionRow {
    pub id: String,
    /// "Payment" or "Transfer" (shown when `mixed`).
    pub kind: String,
    pub created: String,
    pub submitted_by: String,
    pub from: InstructionParty,
    pub to: InstructionParty,
    pub reference: String,
    pub amount: String,
    pub currency: String,
    pub rail: String,
    pub status: String,
    /// "Tue 1 Dec 2026": the day it should arrive.
    pub payment_date: String,
    /// "2026-12-01": the change form's date.
    pub payment_date_iso: String,
    /// Paid by check: a new date is `earliest_check` at the soonest.
    pub by_check: bool,
    /// Pending and not being sent yet, and the viewer's to change (or an admin).
    pub can_cancel: bool,
    pub can_change: bool,
    /// The amount, as the change form starts ("100.00", no thousands separators).
    pub amount_plain: String,
    /// Its file has gone to the bank: the answer is recorded in the Settlement app.
    pub awaiting_bank: bool,
    /// The settlement batch it went in (admins only).
    pub batch: Option<String>,
    /// Paid abroad: "for 100.00 USD + 25.00 USD fee at 0.92".
    pub fx_note: Option<String>,
    pub failure_reason: Option<String>,
}

impl From<ip::Row> for InstructionRow {
    fn from(r: ip::Row) -> Self {
        let party = |p: ip::Party| InstructionParty {
            account_ref: p.account_ref,
            detail: p.detail,
        };
        Self {
            id: r.id.to_string(),
            kind: r.kind,
            created: r.created,
            submitted_by: r.submitted_by,
            from: party(r.from),
            to: party(r.to),
            reference: r.reference,
            amount: r.amount,
            currency: r.currency,
            rail: r.rail.into(),
            status: r.status.to_string(),
            payment_date: r.payment_date,
            payment_date_iso: r.payment_date_iso,
            by_check: r.by_check,
            can_cancel: r.can_cancel,
            can_change: r.can_change,
            amount_plain: r.amount_plain,
            awaiting_bank: r.awaiting_bank,
            batch: r.batch.map(|b| b.to_string()),
            fx_note: r.fx_note,
            failure_reason: r.failure_reason,
        }
    }
}

/// What a new instruction (or a confirmed quote) led to.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
#[serde(tag = "step", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // one per request, straight to JSON
pub enum InstructionStep {
    /// Made: what to say ("Transfer #3 created. …") and its id.
    Created { message: String, id: String },
    /// A payee abroad: the quote to confirm, and why a fresh one (after a stale one).
    Quote {
        quote: FxQuote,
        notice: Option<String>,
    },
}

/// A quote to confirm: the words the page shows, and what to send back to pay at it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct FxQuote {
    // Sent back to `/confirm` as they are.
    pub quote_id: String,
    /// What arrives, in minor units (a string, like every number sent back).
    pub amount_minor: String,
    pub currency: String,
    pub debtor_account: String,
    pub creditor_account: String,
    pub reference: String,
    /// "2026-12-07", or empty for the earliest.
    pub payment_date: String,
    pub idempotency_key: String,
    // Shown.
    pub from: String,
    pub to: String,
    pub source_currency: String,
    pub target_currency: String,
    pub send: String,
    pub fee: String,
    pub total: String,
    pub receive: String,
    pub rate: String,
    pub mid_rate: String,
    /// The Bank's margin: "0.50%".
    pub margin: String,
    pub rail: String,
    /// "wire", for "the Bank's flat fee for a wire payment".
    pub rail_short: String,
    /// "14:02:31" (UTC): two minutes from the quote.
    pub expires: String,
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
}

async fn list(
    pages: &'static InstructionPages,
    ctx: AppContext,
    q: ListQuery,
) -> Result<Json<Instructions>, ApiError> {
    let filter = ip::parse_filter(q.status.as_deref())?;
    let today = dates::today();
    let loaded = ip::load(pages, &ctx, filter).await?;
    let choices = |c: Vec<ip::Choice>| {
        c.into_iter()
            .map(|c| AccountChoice {
                account_ref: c.account_ref,
                label: c.label,
                by_check: c.by_check,
            })
            .collect()
    };
    Ok(Json(Instructions {
        slug: pages.slug.into(),
        noun: pages.noun.into(),
        plural: pages.plural.into(),
        mixed: pages.mixed(),
        from_label: pages.from_label.into(),
        to_label: pages.to_label.into(),
        reference_placeholder: pages.reference_placeholder.into(),
        add_account: pages.add_account.as_ref().map(|l| HeaderLink {
            label: l.label.into(),
            href: l.href.into(),
        }),
        form_note: pages.form_note.into(),
        filter: filter.map(|s: InstructionStatus| s.to_string()),
        rows: loaded.rows.into_iter().map(InstructionRow::from).collect(),
        limit: LIST_LIMIT as i32,
        from_choices: choices(loaded.from_choices),
        to_choices: choices(loaded.to_choices),
        earliest: dates::earliest(false, today).to_string(),
        earliest_check: dates::earliest(true, today).to_string(),
        latest: dates::latest(today).to_string(),
    }))
}

fn refused(msg: String) -> ApiError {
    PageError::BadRequest(msg).into()
}

fn created(pages: &InstructionPages, i: &Instruction) -> InstructionStep {
    let made = if pages.mixed() {
        pages.kind_noun(i.kind)
    } else {
        pages.noun.to_string()
    };
    InstructionStep::Created {
        message: ip::created_message(&made, i),
        id: i.id.to_string(),
    }
}

async fn quoted(
    ctx: &AppContext,
    quote: Quote,
    notice: Option<String>,
    reference: &str,
    payment_date: &str,
    idempotency_key: &str,
) -> InstructionStep {
    let w = ip::quote_words(ctx, &quote).await;
    InstructionStep::Quote {
        quote: FxQuote {
            quote_id: quote.id,
            amount_minor: quote.target_amount_minor.to_string(),
            currency: quote.target_currency.clone(),
            debtor_account: quote.debtor_account,
            creditor_account: quote.creditor_account,
            reference: reference.trim().to_string(),
            payment_date: payment_date.trim().to_string(),
            idempotency_key: idempotency_key.to_string(),
            from: w.from,
            to: w.to,
            source_currency: quote.source_currency,
            target_currency: quote.target_currency,
            send: w.send,
            fee: w.fee,
            total: w.total,
            receive: w.receive,
            rate: quote.rate,
            mid_rate: quote.mid_rate,
            margin: w.margin,
            rail: w.rail.into(),
            rail_short: w.rail_short.into(),
            expires: w.expires,
        },
        notice,
    }
}

async fn answer(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    step: Step,
    reference: &str,
    payment_date: &str,
    idempotency_key: &str,
) -> Result<Json<InstructionStep>, ApiError> {
    match step {
        Step::Created(i) => Ok(Json(created(pages, &i))),
        Step::Quote(q, notice) => Ok(Json(
            quoted(ctx, q, notice, reference, payment_date, idempotency_key).await,
        )),
        Step::Refused(msg) => Err(refused(msg)),
    }
}

async fn create(
    pages: &'static InstructionPages,
    ctx: AppContext,
    mut form: NewForm,
) -> Result<Json<InstructionStep>, ApiError> {
    let step = ip::create_step(pages, &ctx, &mut form).await?;
    answer(
        pages,
        &ctx,
        step,
        &form.reference,
        &form.payment_date,
        &form.idempotency_key,
    )
    .await
}

async fn confirm(
    pages: &'static InstructionPages,
    ctx: AppContext,
    form: ConfirmForm,
) -> Result<Json<InstructionStep>, ApiError> {
    match ip::confirm_step(pages, &ctx, &form).await? {
        // A fresh quote keeps the key: it's still the same payment being confirmed.
        Confirmed::Step(step) => {
            let key =
                ip::require_key(&form.idempotency_key).map_err(|msg| refused(capitalize(&msg)))?;
            answer(pages, &ctx, step, &form.reference, &form.payment_date, &key).await
        }
        Confirmed::Refused(msg) => Err(refused(msg)),
    }
}

async fn change(
    pages: &'static InstructionPages,
    ctx: AppContext,
    id: i64,
    form: ip::ChangeForm,
) -> Result<Json<Done>, ApiError> {
    match ip::change_step(pages, &ctx, id, &form).await? {
        Ok(message) => Ok(Json(Done {
            message,
            id: id.to_string(),
        })),
        Err(why) => Err(refused(why)),
    }
}

async fn cancel(
    pages: &'static InstructionPages,
    ctx: AppContext,
    id: i64,
) -> Result<Json<Done>, ApiError> {
    match ip::cancel_step(pages, &ctx, id).await? {
        None => Ok(Json(Done {
            message: format!("{} #{id} is now cancelled.", pages.noun),
            id: id.to_string(),
        })),
        Some(why) => Err(refused(why)),
    }
}

#[cfg(test)]
mod tests {
    use super::creates_money;

    #[test]
    fn only_creating_or_confirming_a_payment_is_limited() {
        // The middleware sees the path left after `{base}/api` is stripped. The public
        // path is what a browser asks the Bank for.
        for path in [
            "/transfers",
            "/transfers/confirm",
            "/disbursements",
            "/disbursements/confirm",
            "/bill-payments",
            "/bill-payments/confirm",
            "/money/transfers/api/transfers",
            "/money/transfers/api/transfers/confirm",
            "/money/disbursements/api/disbursements",
            "/money/bill-payments/api/bill-payments",
            "/money/bill-payments/api/bill-payments/confirm",
        ] {
            assert!(creates_money(path), "{path}");
        }
        for path in [
            "/transfers/1/cancel",
            "/transfers/1/change",
            "/bills",
            "/billers",
            "/billers/2",
            "/app",
            "/health",
            "/money/transfers/api/transfers/1/cancel",
            "/money/transfers/api/transfers/1/change",
            "/money/bill-payments/api/bills",
            "/money/bill-payments/api/billers",
            "/money/bill-payments/api/billers/2",
            "/money/transfers/api/app",
        ] {
            assert!(!creates_money(path), "{path}");
        }
    }
}
