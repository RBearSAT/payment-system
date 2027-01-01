//! The rules behind every page for one collection of payment instructions (the list
//! with status tabs, a new instruction, Cancel for pending ones), which the React
//! frontend draws from [`crate::instruction_api`].
//!
//! The Funds Transfer, Disbursements and Bill Payment components are each that API plus
//! an [`InstructionPages`] describing their collection, wording and which account
//! families each picker offers. Funds Transfer is payments and transfers together: the
//! Broker says which a new one is (a transfer when the money stays with one person), and
//! the list shows each one's kind.
//!
//! A payee abroad (a foreign bank account) is paid through the correspondent bank in
//! their own currency. The amount can be given in the paying account's currency (what
//! leaves it) or the payee's (what arrives); a quote shows both amounts and the rate,
//! held for two minutes, and pays only once it's confirmed. A quote that has run out (or
//! was used) is replaced by a fresh one to confirm, never silently.
//!
//! Instructions are created `pending`; the Settlement app moves them to `submitted` when
//! it writes their transaction file, and records the bank's answer (completed / failed)
//! after that: the Broker only takes a bank result from the Settlement app.
//!
//! Accounts are picked from a list and sent by reference (`ACC-00001001`); only their
//! masked numbers are ever shown. An app only ever sees and changes instructions of its
//! own collection's kinds.

use std::collections::HashMap;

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
    webapp::{AppContext, NavLink, PageError, capitalize},
};

/// How many instructions the list shows (newest first).
pub(crate) const LIST_LIMIT: i64 = 50;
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
    /// Plain text, not HTML: a link is written `[label](/path)`, and the page draws it
    /// as one (see [`note_is_plain`]).
    pub form_note: &'static str,
}

/// Whether a form note is plain text the page can draw safely: no HTML at all, and every
/// `[label](target)` link going to one of the Bank's own paths.
pub fn note_is_plain(note: &str) -> bool {
    !note.contains(['<', '>'])
        && note.split("](").skip(1).all(|rest| {
            rest.split_once(')').is_some_and(|(target, _)| {
                target.starts_with('/') && !target.starts_with("//") && !target.contains('\\')
            })
        })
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
    pub(crate) fn kind_noun(&self, kind: InstructionKind) -> String {
        if self.mixed() {
            capitalize(kind.label())
        } else {
            self.noun.to_string()
        }
    }
}

// ---- What the list shows ----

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
pub(crate) struct Choice {
    pub(crate) account_ref: String,
    pub(crate) label: String,
    /// Paid by check (a biller with an address only): dated 5 weekdays out at the earliest.
    pub(crate) by_check: bool,
}

/// One side of an instruction, as shown: the reference plus what it is.
pub(crate) struct Party {
    pub(crate) account_ref: String,
    /// e.g. "Jane Doe · US bank XXXXX6789"; empty if the account isn't loaded.
    pub(crate) detail: String,
}

/// One instruction, formatted for display.
pub(crate) struct Row {
    pub(crate) id: i64,
    /// "Payment" or "Transfer", shown when the page holds more than one kind.
    pub(crate) kind: String,
    pub(crate) created: String,
    /// Who submitted it.
    pub(crate) submitted_by: String,
    pub(crate) from: Party,
    pub(crate) to: Party,
    pub(crate) reference: String,
    pub(crate) amount: String,
    pub(crate) currency: String,
    pub(crate) rail: &'static str,
    pub(crate) status: InstructionStatus,
    /// "Tue 1 Dec 2026".
    pub(crate) payment_date: String,
    /// "2026-12-01", for the change form.
    pub(crate) payment_date_iso: String,
    /// Paid by check: a new date is 5 weekdays out at the earliest.
    pub(crate) by_check: bool,
    /// Can still be cancelled or changed: pending, its window not open yet, and the
    /// viewer submitted it (or is an admin).
    pub(crate) can_cancel: bool,
    pub(crate) can_change: bool,
    /// The amount as typed back into the change form ("100.00" → "100.00").
    pub(crate) amount_plain: String,
    /// Submitted: the bank's answer is recorded in the Settlement app.
    pub(crate) awaiting_bank: bool,
    /// Admins: the settlement batch it went in, for a link to its page.
    pub(crate) batch: Option<i64>,
    /// Paid abroad: what it cost, at what rate ("for 100.84 USD at 148.7475").
    pub(crate) fx_note: Option<String>,
    /// Failed: why, when the bank said.
    pub(crate) failure_reason: Option<String>,
}

impl Row {
    fn new(i: Instruction, accounts: &HashMap<&str, &Account>) -> Self {
        let today = crate::dates::today();
        let mine = crate::users::acting_is_admin()
            || crate::users::acting_user().is_some_and(|me| *me == *i.submitted_by);
        let changeable = mine && i.changeable(today);
        let amount_plain = money::format_amount(i.amount_minor, &i.currency).replace(',', "");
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
            payment_date: i.payment_date.format("%a %-d %b %Y").to_string(),
            payment_date_iso: i.payment_date.to_string(),
            by_check: crate::dates::by_check(i.rail),
            // Whoever submitted it may cancel or change it, and an admin any, until it's
            // being sent (the Broker checks).
            can_cancel: changeable,
            can_change: changeable,
            amount_plain,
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

/// What the list and its form show: the rows, and the From/To pickers' accounts.
pub(crate) struct Loaded {
    pub(crate) rows: Vec<Row>,
    pub(crate) from_choices: Vec<Choice>,
    pub(crate) to_choices: Vec<Choice>,
}

/// The list (one status, or all) and the pickers, for the page and the API.
pub(crate) async fn load(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    filter: Option<InstructionStatus>,
) -> Result<Loaded, PageError> {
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
            // A certificate of deposit is never a payment's source, and once funded (when
            // it's active) takes nothing more in: it's on neither picker.
            .filter(|a| a.status == AccountStatus::Active && !a.is_certificate() && offered(a))
            .map(|a| Choice {
                account_ref: a.account_ref.clone(),
                label: choice_label(a),
                by_check: a.kind == AccountKind::Biller
                    && a.details.paid_by == Some(crate::billers::PaidBy::Check),
            })
            .collect()
    };
    Ok(Loaded {
        rows: instructions
            .into_iter()
            .map(|i| Row::new(i, &by_ref))
            .collect(),
        from_choices: choices(pages.from),
        to_choices: choices(pages.to),
    })
}

pub(crate) fn parse_filter(raw: Option<&str>) -> Result<Option<InstructionStatus>, PageError> {
    match raw {
        None | Some("") => Ok(None),
        Some(s) => s.parse().map(Some).map_err(PageError::BadRequest),
    }
}

// ---- A new one ----

#[derive(Clone, Deserialize)]
pub(crate) struct NewForm {
    #[serde(default)]
    pub(crate) amount: String,
    #[serde(default)]
    pub(crate) currency: String,
    #[serde(default)]
    pub(crate) debtor_account: String,
    #[serde(default)]
    pub(crate) creditor_account: String,
    #[serde(default)]
    pub(crate) reference: String,
    /// "2026-12-07", or empty for the earliest (see `dates`).
    #[serde(default)]
    pub(crate) payment_date: String,
    /// One per form shown, kept through a refusal or a quote, so the same form sent
    /// twice makes one instruction (see `IDEMPOTENCY_HEADER`). Required: a request
    /// without one is refused, rather than given a fresh key.
    #[serde(default)]
    pub(crate) idempotency_key: String,
}

/// A form's payment date: none (the earliest) when it's blank.
pub(crate) fn form_date(raw: &str) -> Result<Option<chrono::NaiveDate>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .map(Some)
        .map_err(|_| format!("the payment date {raw:?} isn't a date like 2026-12-07"))
}

impl Default for NewForm {
    fn default() -> Self {
        Self {
            amount: String::new(),
            currency: "USD".into(),
            debtor_account: String::new(),
            creditor_account: String::new(),
            reference: String::new(),
            payment_date: String::new(),
            idempotency_key: new_idempotency_key(),
        }
    }
}

/// The form's idempotency key. A missing or unusable one is refused. Giving it a fresh
/// key here would make a replay of the same request a new instruction.
pub(crate) fn require_key(key: &str) -> Result<String, String> {
    let key = key.trim();
    if valid_idempotency_key(key) {
        Ok(key.to_string())
    } else {
        Err(
            "an idempotency_key is required: 16 to 64 letters, digits, - or _ (a UUID fits). \
             Send the same key again to retry, so this isn't made twice"
                .into(),
        )
    }
}

impl NewForm {
    /// Turn the form into a validated instruction, using the same rules as the Broker.
    /// (`kind` is only for the checks: the collection the page sends it to decides.)
    pub(crate) fn to_instruction(&self, kind: InstructionKind) -> Result<NewInstruction, String> {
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
            payment_date: form_date(&self.payment_date)?,
        }
        .normalized()
    }
}

/// What a new instruction's form led to (the page and the API answer each the same).
#[allow(clippy::large_enum_variant)] // returned once per request, then matched
pub(crate) enum Step {
    /// Made: a domestic one, or one abroad at a confirmed quote.
    Created(Instruction),
    /// A payee abroad: the quote to confirm (with why a fresh one, after a stale one).
    Quote(Quote, Option<String>),
    /// Refused: why, for the form (shown again with what was typed).
    Refused(String),
}

/// Create one from the form, or (a payee abroad) quote it first.
pub(crate) async fn create_step(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    form: &mut NewForm,
) -> Result<Step, PageError> {
    form.idempotency_key = match require_key(&form.idempotency_key) {
        Ok(key) => key,
        Err(msg) => return Ok(Step::Refused(capitalize(&msg))),
    };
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
        return quote_for(pages, ctx, form, payer, payee).await;
    }
    let new = match form.to_instruction(pages.collection.kinds()[0]) {
        Ok(new) => new,
        Err(msg) => return Ok(Step::Refused(capitalize(&msg))),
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
        Ok(created) => Ok(Step::Created(created)),
        // Our checks passed but the Broker still refused: show its reason on the form.
        Err(BrokerError::Rejected(msg)) => Ok(Step::Refused(capitalize(&msg))),
        Err(e) => Err(e.into()),
    }
}

// ---- Paying abroad: the quote, then confirm it ----

/// Quote paying `payee` abroad from `payer`, in whichever of their currencies the form's
/// amount is in.
async fn quote_for(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    form: &NewForm,
    payer: Option<&Account>,
    payee: &Account,
) -> Result<Step, PageError> {
    let Some(payer) = payer else {
        return Ok(Step::Refused(format!(
            "Choose the {} account.",
            pages.from_label.to_lowercase()
        )));
    };
    let currency = form.currency.trim().to_ascii_uppercase();
    let sending = if currency == payer.currency {
        true
    } else if currency == payee.currency {
        false
    } else {
        return Ok(Step::Refused(format!(
            "Give the amount in {} (what leaves {}) or in {} (what {} receives).",
            payer.currency, payer.account_ref, payee.currency, payee.name
        )));
    };
    let amount = match money::parse_amount(&form.amount, &currency) {
        Ok(a) => a,
        Err(msg) => return Ok(Step::Refused(capitalize(&msg))),
    };
    let new = NewQuote {
        debtor_account: payer.account_ref.clone(),
        creditor_account: payee.account_ref.clone(),
        send_amount_minor: sending.then_some(amount),
        receive_amount_minor: (!sending).then_some(amount),
    };
    match ctx.broker.create_quote(&new).await {
        Ok(quote) => Ok(Step::Quote(quote, None)),
        Err(BrokerError::Rejected(msg)) => Ok(Step::Refused(capitalize(&msg))),
        Err(BrokerError::Unavailable(msg)) => {
            tracing::warn!("couldn't get a quote: {msg}");
            Ok(Step::Refused("Payments abroad aren't available right now: the exchange rate couldn't be fetched. Try again in a minute.".into()))
        }
        Err(e) => Err(e.into()),
    }
}

/// A quote, worded for a person (the page and the API show the same).
pub(crate) struct QuoteWords {
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) send: String,
    pub(crate) fee: String,
    pub(crate) total: String,
    pub(crate) receive: String,
    pub(crate) margin: String,
    pub(crate) rail: &'static str,
    pub(crate) rail_short: &'static str,
    pub(crate) expires: String,
}

pub(crate) async fn quote_words(ctx: &AppContext, quote: &Quote) -> QuoteWords {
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
    QuoteWords {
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
    }
}

#[derive(Deserialize)]
pub(crate) struct ConfirmForm {
    pub(crate) quote_id: String,
    pub(crate) amount_minor: String,
    pub(crate) currency: String,
    pub(crate) debtor_account: String,
    pub(crate) creditor_account: String,
    #[serde(default)]
    pub(crate) reference: String,
    #[serde(default)]
    pub(crate) payment_date: String,
    #[serde(default)]
    pub(crate) idempotency_key: String,
}

/// Pay abroad at the quote confirmed. A stale quote (run out, used, or not theirs) is a
/// fresh one for the same amount received, to confirm again: the rate may have moved.
/// Refused: why ([`Confirmed::Refused`]).
#[allow(clippy::large_enum_variant)]
pub(crate) enum Confirmed {
    Step(Step),
    Refused(String),
}

pub(crate) async fn confirm_step(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    form: &ConfirmForm,
) -> Result<Confirmed, PageError> {
    let amount_minor: i64 = form
        .amount_minor
        .trim()
        .parse()
        .map_err(|_| PageError::BadRequest("The amount isn't a number.".into()))?;
    let key = match require_key(&form.idempotency_key) {
        Ok(key) => key,
        Err(msg) => return Ok(Confirmed::Refused(capitalize(&msg))),
    };
    let new = NewInstruction {
        kind: pages.collection.kinds()[0],
        amount_minor,
        currency: form.currency.clone(),
        debtor_account: form.debtor_account.clone(),
        creditor_account: form.creditor_account.clone(),
        reference: form.reference.clone(),
        fx_quote_id: Some(form.quote_id.clone()),
        payment_date: form_date(&form.payment_date)
            .map_err(|e| PageError::BadRequest(capitalize(&e)))?,
    }
    .normalized()
    .map_err(|e| PageError::BadRequest(capitalize(&e)))?;
    let refused = |msg: String| Confirmed::Refused(capitalize(&msg));
    match ctx
        .broker
        .create_instruction(pages.collection, &NewTransaction::from(&new), &key)
        .await
    {
        Ok(created) => Ok(Confirmed::Step(Step::Created(created))),
        Err(BrokerError::Rejected(msg)) if stale_quote(&msg) => {
            let again = NewQuote {
                debtor_account: new.debtor_account.clone(),
                creditor_account: new.creditor_account.clone(),
                send_amount_minor: None,
                receive_amount_minor: Some(new.amount_minor),
            };
            match ctx.broker.create_quote(&again).await {
                Ok(quote) => Ok(Confirmed::Step(Step::Quote(
                    quote,
                    Some(format!(
                        "{}. Here's a new quote: check it and confirm again.",
                        capitalize(msg.split(':').next().unwrap_or(&msg))
                    )),
                ))),
                Err(BrokerError::Rejected(m)) => Ok(refused(m)),
                Err(e) => Err(e.into()),
            }
        }
        Err(BrokerError::Rejected(msg)) => Ok(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

/// What to say once `made` #`id` is created (the list after a redirect, and the API).
pub(crate) fn created_message(made: &str, i: &Instruction) -> String {
    // With the amount as it was understood, so a slip shows while it can be cancelled.
    let (id, date) = (
        i.id,
        format!(
            "{}: {} {}",
            i.payment_date.format("%a %-d %b %Y"),
            money::format_amount(i.amount_minor, &i.currency),
            i.currency
        ),
    );
    let until = if i.sends_on > crate::dates::today() {
        format!(
            " It can be changed or cancelled until {}.",
            i.sends_on.format("%a %-d %b")
        )
    } else {
        String::new()
    };
    if !i.rail.is_filed() {
        format!(
            "{made} #{id} scheduled for {date}. The money stays at this Bank, so it's booked that day.{until}"
        )
    } else if i.sends_on > crate::dates::today() {
        format!("{made} #{id} scheduled for {date}.{until}")
    } else {
        format!(
            "{made} #{id} scheduled for {date}. It's sent to the bank in the next transaction file."
        )
    }
}

fn stale_quote(msg: &str) -> bool {
    msg.contains("quote") && (msg.contains("get a new one") || msg.contains("get your own"))
}

// ---- Change ----

/// The change form: a new amount (as typed) and payment date ("2026-12-07").
#[derive(Deserialize, Default)]
pub(crate) struct ChangeForm {
    #[serde(default)]
    pub(crate) amount: String,
    #[serde(default)]
    pub(crate) payment_date: String,
}

/// Change instruction `id`: the message to show when it was, else why not (`Err` is for
/// a failure to ask).
pub(crate) async fn change_step(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    id: i64,
    form: &ChangeForm,
) -> Result<Result<String, String>, PageError> {
    let current = ctx.broker.get_instruction(pages.collection, id).await?;
    let amount = if form.amount.trim().is_empty() {
        None
    } else {
        match money::parse_amount(&form.amount, &current.currency) {
            Ok(a) if a != current.amount_minor => Some(a),
            Ok(_) => None,
            Err(e) => return Ok(Err(capitalize(&e))),
        }
    };
    let date = match form_date(&form.payment_date) {
        Ok(Some(d)) if d != current.payment_date => Some(d),
        Ok(_) => None,
        Err(e) => return Ok(Err(capitalize(&e))),
    };
    if amount.is_none() && date.is_none() {
        return Ok(Err("Nothing to change: that's what it already is.".into()));
    }
    let change = crate::instructions::InstructionChange {
        amount_minor: amount,
        payment_date: date,
    };
    match ctx
        .broker
        .change_instruction(pages.collection, id, &change)
        .await
    {
        Ok(i) => Ok(Ok(format!(
            "{} #{id} changed: {} {} on {}.",
            pages.kind_noun(i.kind),
            money::format_amount(i.amount_minor, &i.currency),
            i.currency,
            i.payment_date.format("%a %-d %b %Y")
        ))),
        Err(BrokerError::Rejected(msg)) => Ok(Err(capitalize(&msg))),
        Err(e) => Err(e.into()),
    }
}

// ---- Cancel ----

/// Cancel instruction `id`: `Ok(None)` when it was, else why not.
pub(crate) async fn cancel_step(
    pages: &'static InstructionPages,
    ctx: &AppContext,
    id: i64,
) -> Result<Option<String>, PageError> {
    // Only this app's kinds: the Broker's path for them (`/v1/instructions/{id}/cancel`)
    // answers 404 for a bill payment, so Funds Transfer can't change one.
    match ctx.broker.cancel_instruction(pages.collection, id).await {
        Ok(_) => Ok(None),
        // E.g. it was cancelled elsewhere, or its file was written meanwhile: say why.
        Err(BrokerError::Rejected(msg)) => {
            let latest = ctx.broker.get_instruction(pages.collection, id).await?;
            Ok(Some(if latest.status.is_final() {
                format!(
                    "{} #{id} is already {} and can't be changed.",
                    pages.noun, latest.status
                )
            } else {
                capitalize(&msg)
            }))
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod note_tests {
    use super::note_is_plain;

    #[test]
    fn plain_notes() {
        assert!(note_is_plain(
            "Pay bills under [My bills](/money/bill-payments/bills)."
        ));
        assert!(note_is_plain("No links at all."));
        for bad in [
            "<a href=\"/x\">x</a>",
            "[x](https://evil.example)",
            "[x](//evil.example)",
            "[x](javascript:alert(1))",
            "[x](/unclosed",
        ] {
            assert!(!note_is_plain(bad), "{bad}");
        }
    }
}
