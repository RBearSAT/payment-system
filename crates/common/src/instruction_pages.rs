//! A ready-made set of pages for one collection of payment instructions: a list with
//! status tabs, a form to create one, and Cancel for pending ones.
//!
//! The Funds Transfer, Disbursements and Bill Payment components are each this module
//! plus an [`InstructionPages`] describing their collection, wording and which account
//! families each picker offers. Funds Transfer is payments and transfers together: the
//! Broker says which a new one is (a transfer when the money stays with one person), and
//! the list shows each one's kind. For `slug = "transfers"` the routes are:
//!
//! | Method | Path                      | What                                               |
//! |--------|---------------------------|----------------------------------------------------|
//! | GET    | `/`                       | List (`?status=` tabs) + new-instruction form      |
//! | POST   | `/transfers`              | Create one, then back to the list (abroad: quote)  |
//! | POST   | `/transfers/confirm`      | Pay abroad at the quote just shown                 |
//! | POST   | `/transfers/{id}/status`  | Cancel a pending one                               |
//!
//! A payee abroad (a foreign bank account) is paid through the correspondent bank in
//! their own currency. The amount can be given in the paying account's currency (what
//! leaves it) or the payee's (what arrives); the page shows a quote with both amounts and
//! the rate, held for two minutes, and pays only once it's confirmed. A quote that has
//! run out (or was used) is replaced by a fresh one to confirm, never silently.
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
//! An app only ever sees and changes instructions of its own collection's kinds.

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
    accounts::{Account, AccountKind, AccountStatus},
    broker::BrokerError,
    fx::{NewQuote, Quote},
    instructions::{
        Collection, Instruction, InstructionKind, InstructionStatus, NewInstruction,
        NewTransaction, new_idempotency_key, valid_idempotency_key,
    },
    money,
    webapp::{AppContext, AppInfo, NavLink, Notice, PageError, Tab, capitalize, render},
};

/// How many instructions the list shows (newest first).
const LIST_LIMIT: i64 = 50;
/// How many accounts are loaded to label the list and fill the From/To pickers.
const ACCOUNT_LIMIT: i64 = 200;

/// Which instructions the pages manage, and how to talk about them.
pub struct InstructionPages {
    /// One kind's collection, or payments and transfers together.
    pub collection: Collection,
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
    /// Which (active) accounts the From and To pickers offer.
    pub from: fn(&Account) -> bool,
    pub to: fn(&Account) -> bool,
    /// Where to add an account the To picker could offer (absolute path), shown beside it.
    pub add_account: Option<NavLink>,
    /// The note under the form: what may be paid, and how. Fixed text, never user input.
    pub form_note: &'static str,
}

/// Both pickers of Funds Transfer and Disbursements: deposit accounts only, the Bank's own
/// (ACC-) and other banks' (EXT-, in the US or abroad). A card never pays, and is only
/// paid as a bill, in Bill Payment; bills (BIL-) are paid there too.
pub fn deposit_accounts(a: &Account) -> bool {
    matches!(
        a.kind,
        AccountKind::Deposit | AccountKind::UsBank | AccountKind::ForeignBank
    )
}

/// What Bill Payment pays from: the Bank's own deposit accounts.
pub fn pays_bills(a: &Account) -> bool {
    a.kind == AccountKind::Deposit
}

/// What Bill Payment pays: bills (BIL-), and the Bank's own credit cards.
pub fn is_a_bill(a: &Account) -> bool {
    matches!(a.kind, AccountKind::Biller | AccountKind::CreditCard)
}

impl InstructionPages {
    /// More than one kind: the list says which each one is.
    pub fn mixed(&self) -> bool {
        self.collection.kinds().len() > 1
    }

    /// What the quote page calls it: "payment" on a page of more than one kind (abroad,
    /// it's a payment whoever it's to), the page's own noun otherwise.
    pub fn abroad_noun(&self) -> String {
        if self.mixed() {
            "payment".into()
        } else {
            self.noun.to_lowercase()
        }
    }

    /// What a new one is called before the Broker says which kind it is: "Payment".
    fn kind_noun(&self, kind: InstructionKind) -> String {
        if self.mixed() {
            capitalize(kind.label())
        } else {
            self.noun.to_string()
        }
    }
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
            &format!("/{}/confirm", pages.slug),
            post(move |State(ctx), Form(form)| confirm(pages, ctx, form)),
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

/// A picker's label for `a`: an account abroad says what the Bank charges to pay it.
fn choice_label(a: &Account) -> String {
    match (a.kind, a.details.scheme) {
        (crate::accounts::AccountKind::ForeignBank, Some(scheme)) => format!(
            "{} · abroad: {} USD fee",
            a.short_label(),
            money::format_amount(crate::fx::abroad_fee_minor(scheme), "USD")
        ),
        _ => a.short_label(),
    }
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
    /// "Payment" or "Transfer", shown when the page holds more than one kind.
    kind: String,
    created: String,
    /// Who submitted it.
    submitted_by: String,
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
    /// Admins: the settlement batch it went in, for a link to its page.
    batch: Option<i64>,
    /// Paid abroad: what it cost, at what rate ("for 100.84 USD at 148.7475").
    fx_note: Option<String>,
    /// Failed: why, when the bank said.
    failure_reason: Option<String>,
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
        // Paid to someone at this Bank, into one of the viewer's own deposits: say which.
        let mut to = party(i.creditor_account);
        if let Some(into) = &i.paid_into {
            let mine = accounts
                .get(into.as_str())
                .map(|a| format!("{} · {}", a.name, a.details.number_masked))
                .unwrap_or_default();
            to.detail = format!("into {into} {mine}").trim_end().to_string();
        }
        Self {
            id: i.id,
            kind: capitalize(i.kind.label()),
            created: i.created_at.format("%Y-%m-%d %H:%M").to_string(),
            amount: money::format_amount(i.amount_minor, &i.currency),
            currency: i.currency,
            from: party(i.debtor_account),
            to,
            reference: i.reference,
            rail: i.rail.label(),
            // Whoever submitted it may cancel it, and an admin any (the Broker checks).
            can_cancel: i.status.can_become(InstructionStatus::Cancelled)
                && (crate::users::acting_is_admin()
                    || crate::users::acting_user().is_some_and(|me| *me == *i.submitted_by)),
            submitted_by: i.submitted_by,
            awaiting_bank: i.status == InstructionStatus::Submitted,
            batch: i.batch_id.filter(|_| crate::users::acting_is_admin()),
            fx_note: i.fx.as_ref().map(|f| {
                let fee = if f.fee_minor > 0 {
                    format!(
                        " + {} {} fee",
                        money::format_amount(f.fee_minor, &f.source_currency),
                        f.source_currency
                    )
                } else {
                    String::new()
                };
                format!(
                    "for {} {}{fee} at {}",
                    money::format_amount(f.source_amount_minor, &f.source_currency),
                    f.source_currency,
                    f.rate
                )
            }),
            failure_reason: i.failure_reason,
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
            .list_instructions(Some(pages.collection), filter, LIST_LIMIT),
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
    let choices = |offered: fn(&Account) -> bool| {
        accounts
            .iter()
            .filter(|a| a.status == AccountStatus::Active && offered(a))
            .map(|a| Choice {
                account_ref: a.account_ref.clone(),
                label: choice_label(a),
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
        from_choices: choices(pages.from),
        to_choices: choices(pages.to),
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
    /// With `created`, on a page of more than one kind: which the Broker made it.
    #[serde(rename = "as")]
    made_as: Option<String>,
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
    // Which kind it became (parsed, so only a known kind's name is ever shown).
    let made = q
        .made_as
        .as_deref()
        .and_then(|k| k.parse::<InstructionKind>().ok())
        .filter(|k| pages.collection.holds(*k))
        .map_or_else(|| pages.noun.to_string(), |k| pages.kind_noun(k));
    let notice = match (q.created, q.changed, q.to.as_deref().map(str::parse)) {
        (Some(id), _, _) if q.booked.is_some() => Some(Notice::info(format!(
            "{made} #{id} completed: the money stays at this Bank, so it was booked at once."
        ))),
        (Some(id), _, _) => Some(Notice::info(format!(
            "{made} #{id} created. It's sent to the bank in the next transaction file."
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

#[derive(Clone, Deserialize)]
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
    /// One per form shown, kept through a refusal or a quote, so the same form sent
    /// twice makes one instruction (see `IDEMPOTENCY_HEADER`).
    #[serde(default)]
    idempotency_key: String,
}

impl Default for NewForm {
    fn default() -> Self {
        Self {
            amount: String::new(),
            currency: "USD".into(),
            debtor_account: String::new(),
            creditor_account: String::new(),
            reference: String::new(),
            idempotency_key: new_idempotency_key(),
        }
    }
}

/// The form's key, or a fresh one if it came without a usable one (a page from before
/// keys): that submit is then simply unprotected.
fn key_or_new(key: &str) -> String {
    if valid_idempotency_key(key.trim()) {
        key.trim().to_string()
    } else {
        new_idempotency_key()
    }
}

impl NewForm {
    /// Turn the form into a validated instruction, using the same rules as the Broker.
    /// (`kind` is only for the checks: the collection the page sends it to decides.)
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
    mut form: NewForm,
) -> Result<Response, PageError> {
    form.idempotency_key = key_or_new(&form.idempotency_key);
    // A payee abroad: quote it first, and pay once it's confirmed.
    let accounts = ctx
        .broker
        .list_accounts(&[], None, ACCOUNT_LIMIT)
        .await
        .unwrap_or_default();
    let find = |r: &str| accounts.iter().find(|a| a.account_ref == r.trim());
    if let Some(payee) = find(&form.creditor_account).filter(|a| a.kind == AccountKind::ForeignBank)
    {
        let payer = find(&form.debtor_account);
        return quote_step(pages, &ctx, &form, payer, payee).await;
    }
    let new = match form.to_instruction(pages.collection.kinds()[0]) {
        Ok(new) => new,
        Err(msg) => {
            return list_page(pages, &ctx, None, None, form, Some(capitalize(&msg))).await;
        }
    };
    match ctx
        .broker
        .create_instruction(
            pages.collection,
            &NewTransaction::from(&new),
            &form.idempotency_key,
        )
        .await
    {
        Ok(created) => Ok(Redirect::to(&created_url(pages, &created)).into_response()),
        // Our checks passed but the Broker still refused: show its reason on the form.
        Err(BrokerError::Rejected(msg)) => {
            list_page(pages, &ctx, None, None, form, Some(capitalize(&msg))).await
        }
        Err(e) => Err(e.into()),
    }
}

// ---- Paying abroad: the quote, then POST /{slug}/confirm ----

#[derive(Template)]
#[template(path = "quote.html")]
struct QuotePage {
    app: &'static AppInfo,
    pages: &'static InstructionPages,
    notice: Option<Notice>,
    quote: Quote,
    from: String,
    to: String,
    send: String,
    /// The Bank's fee, and what leaves the account with it.
    fee: String,
    total: String,
    receive: String,
    margin: String,
    rail: &'static str,
    /// "wire", "Bacs", "SEPA".
    rail_short: &'static str,
    expires: String,
    reference: String,
    /// Carried to the confirm form: the form's own key.
    idempotency_key: String,
}

/// Quote the form's payment to `payee` (abroad) and show it to confirm.
async fn quote_step(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    form: &NewForm,
    payer: Option<&Account>,
    payee: &Account,
) -> Result<Response, PageError> {
    let refuse = |msg: String| async move {
        list_page(pages, ctx, None, None, form.clone(), Some(msg)).await
    };
    let Some(payer) = payer else {
        return refuse(format!(
            "Choose the {} account.",
            pages.from_label.to_lowercase()
        ))
        .await;
    };
    let currency = form.currency.trim().to_ascii_uppercase();
    let sending = if currency == payer.currency {
        true
    } else if currency == payee.currency {
        false
    } else {
        return refuse(format!(
            "Give the amount in {} (what leaves {}) or in {} (what {} receives).",
            payer.currency, payer.account_ref, payee.currency, payee.name
        ))
        .await;
    };
    let amount = match money::parse_amount(&form.amount, &currency) {
        Ok(a) => a,
        Err(msg) => return refuse(capitalize(&msg)).await,
    };
    let new = NewQuote {
        debtor_account: payer.account_ref.clone(),
        creditor_account: payee.account_ref.clone(),
        send_amount_minor: sending.then_some(amount),
        receive_amount_minor: (!sending).then_some(amount),
    };
    match ctx.broker.create_quote(&new).await {
        Ok(quote) => {
            quote_page(
                pages,
                ctx,
                quote,
                form.reference.trim(),
                &form.idempotency_key,
                None,
            )
            .await
        }
        Err(BrokerError::Rejected(msg)) => refuse(capitalize(&msg)).await,
        Err(BrokerError::Unavailable(msg)) => {
            tracing::warn!("couldn't get a quote: {msg}");
            refuse("Payments abroad aren't available right now: the exchange rate couldn't be fetched. Try again in a minute.".into()).await
        }
        Err(e) => Err(e.into()),
    }
}

async fn quote_page(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    quote: Quote,
    reference: &str,
    idempotency_key: &str,
    notice: Option<Notice>,
) -> Result<Response, PageError> {
    // Who's who, by name (the quote has only references); without them it still shows.
    let accounts = ctx
        .broker
        .list_accounts(&[], None, ACCOUNT_LIMIT)
        .await
        .unwrap_or_default();
    let name = |r: &str| {
        accounts
            .iter()
            .find(|a| a.account_ref == r)
            .map(|a| {
                format!(
                    "{} · {} {}",
                    a.name,
                    a.kind.label(),
                    a.details.number_masked
                )
            })
            .unwrap_or_default()
    };
    let page = render(QuotePage {
        app: ctx.app,
        pages,
        notice,
        from: name(&quote.debtor_account),
        to: name(&quote.creditor_account),
        send: money::format_amount(quote.source_amount_minor, &quote.source_currency),
        fee: money::format_amount(quote.fee_minor, &quote.source_currency),
        total: money::format_amount(
            quote.source_amount_minor + quote.fee_minor,
            &quote.source_currency,
        ),
        receive: money::format_amount(quote.target_amount_minor, &quote.target_currency),
        margin: format!("{}.{:02}%", quote.margin_bps / 100, quote.margin_bps % 100),
        rail: match quote.rail {
            crate::instructions::Rail::Wire => "Wire, through the correspondent bank",
            crate::instructions::Rail::Bacs => "Bacs, through the correspondent bank",
            crate::instructions::Rail::Sepa => "SEPA, through the correspondent bank",
            other => other.label(),
        },
        rail_short: match quote.rail {
            crate::instructions::Rail::Wire => "wire",
            other => other.label(),
        },
        expires: quote.expires_at.format("%H:%M:%S").to_string(),
        reference: reference.to_string(),
        idempotency_key: idempotency_key.to_string(),
        quote,
    })?;
    Ok(page.into_response())
}

#[derive(Deserialize)]
struct ConfirmForm {
    quote_id: String,
    amount_minor: String,
    currency: String,
    debtor_account: String,
    creditor_account: String,
    #[serde(default)]
    reference: String,
    #[serde(default)]
    idempotency_key: String,
}

async fn confirm(
    pages: &'static InstructionPages,
    ctx: AppContext,
    form: ConfirmForm,
) -> Result<Response, PageError> {
    let amount_minor: i64 = form
        .amount_minor
        .trim()
        .parse()
        .map_err(|_| PageError::BadRequest("The amount isn't a number.".into()))?;
    let key = key_or_new(&form.idempotency_key);
    let new = NewInstruction {
        kind: pages.collection.kinds()[0],
        amount_minor,
        currency: form.currency.clone(),
        debtor_account: form.debtor_account.clone(),
        creditor_account: form.creditor_account.clone(),
        reference: form.reference.clone(),
        fx_quote_id: Some(form.quote_id.clone()),
    }
    .normalized()
    .map_err(|e| PageError::BadRequest(capitalize(&e)))?;
    match ctx
        .broker
        .create_instruction(pages.collection, &NewTransaction::from(&new), &key)
        .await
    {
        Ok(created) => Ok(Redirect::to(&created_url(pages, &created)).into_response()),
        // The quote ran out, was used, or isn't theirs: offer a fresh one for the same
        // amount received, to confirm again. The rate may have moved, so it's shown.
        Err(BrokerError::Rejected(msg)) if stale_quote(&msg) => {
            let again = NewQuote {
                debtor_account: new.debtor_account.clone(),
                creditor_account: new.creditor_account.clone(),
                send_amount_minor: None,
                receive_amount_minor: Some(new.amount_minor),
            };
            match ctx.broker.create_quote(&again).await {
                Ok(quote) => {
                    let notice = Notice::error(format!(
                        "{}. Here's a new quote: check it and confirm again.",
                        capitalize(msg.split(':').next().unwrap_or(&msg))
                    ));
                    quote_page(pages, &ctx, quote, &new.reference, &key, Some(notice)).await
                }
                Err(BrokerError::Rejected(m)) => refused(pages, &ctx, &new, &key, m).await,
                Err(e) => Err(e.into()),
            }
        }
        Err(BrokerError::Rejected(msg)) => refused(pages, &ctx, &new, &key, msg).await,
        Err(e) => Err(e.into()),
    }
}

/// Back to the list after a create, saying what was made: which kind (on a page of more
/// than one) and whether it was booked at once.
fn created_url(pages: &InstructionPages, created: &Instruction) -> String {
    let mut url = format!("{}?created={}", crate::webapp::base(), created.id);
    if pages.mixed() {
        url.push_str(&format!("&as={}", created.kind.as_str()));
    }
    if !created.rail.is_filed() {
        url.push_str("&booked=1");
    }
    url
}

/// Whether the Broker turned the quote down for being out of date, used or someone else's.
fn stale_quote(msg: &str) -> bool {
    msg.contains("quote") && (msg.contains("get a new one") || msg.contains("get your own"))
}

/// Back to the form, filled in with what they were paying, and why it was refused.
async fn refused(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    new: &NewInstruction,
    idempotency_key: &str,
    msg: String,
) -> Result<Response, PageError> {
    let form = NewForm {
        amount: money::format_amount(new.amount_minor, &new.currency).replace(',', ""),
        currency: new.currency.clone(),
        debtor_account: new.debtor_account.clone(),
        creditor_account: new.creditor_account.clone(),
        reference: new.reference.clone(),
        idempotency_key: idempotency_key.to_string(),
    };
    list_page(pages, ctx, None, None, form, Some(capitalize(&msg))).await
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

    // Only this app's kinds: the Broker's path for them (`/v1/instructions/{id}/cancel`)
    // answers 404 for a bill payment, so Funds Transfer can't change one.
    match ctx.broker.cancel_instruction(pages.collection, id).await {
        Ok(_) => {
            let back = list_url(filter);
            let sep = if back.contains('?') { '&' } else { '?' };
            Ok(Redirect::to(&format!("{back}{sep}changed={id}&to={next}")).into_response())
        }
        // E.g. it was cancelled elsewhere, or its file was written meanwhile: re-show the
        // list with the reason.
        Err(BrokerError::Rejected(msg)) => {
            let latest = ctx.broker.get_instruction(pages.collection, id).await?;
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
