//! The Settlement pages:
//!
//! | Method | Path      | What                                                        |
//! |--------|-----------|-------------------------------------------------------------|
//! | GET    | `/`       | Pending instructions per rail, and the latest batches       |
//! | POST   | `/files`  | Write the transaction file for one rail, then back to `/`   |
//! | POST   | `/results/{id}` | Record the bank's answer: `completed` or `failed`     |
//! | GET    | `/batches/{id}` | One batch: its file, totals and every entry in it (masked) |
//!
//! Writing a file:
//!
//! 1. **claim** pending instructions on the rail from the Broker (it re-checks their
//!    accounts and moves them to `submitted`);
//! 2. **open** each party's sealed number with our private key, in memory;
//! 3. **build** the file and **write** it to the outbox;
//! 4. tell the Broker it's **written** (or **release** the batch if anything failed, so
//!    its instructions go back to `pending`).
//!
//! Once a file has gone, the bank's answer for each instruction in it is recorded here
//! too (Complete / Fail): the Broker only takes a bank result with this app's token.
//!
//! The page shows file names, counts, totals and hashes, never a file's contents.

use common::accounts::AccountFamily;

use crate::correspondent::Sent;
use std::sync::Arc;

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::Utc;
use common::{
    broker::BrokerError,
    instructions::{Instruction, InstructionStatus, Rail},
    money,
    settlement::{Batch, BatchDetail, BatchStatus, Claim, SettlementItem},
    webapp::{AppContext, AppInfo, Notice, PageError, capitalize, render},
};
use sealing::OpeningKey;
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::{
    client::SettlementClient,
    files::{self, OpenedItem, OpenedParty, Originator},
    outbox::Outbox,
};

/// Everything the Settlement pages need besides the shared app context.
pub struct Settlement {
    pub client: SettlementClient,
    pub opening_key: OpeningKey,
    pub outbox: Outbox,
    pub originator: Originator,
    /// Where Bacs, SEPA and wire files go (`None`: those rails can't be sent).
    pub correspondent: Option<common::correspondent::CorrespondentClient>,
}

pub fn routes(settlement: Arc<Settlement>) -> Router<AppContext> {
    let s1 = settlement.clone();
    Router::new()
        .route(
            "/",
            get(move |State(ctx), Query(q)| overview(s1.clone(), ctx, q)),
        )
        .route("/batches/{id}", {
            let s = settlement.clone();
            get(move |State(ctx), Path(id), Query(q)| batch_page(s.clone(), ctx, id, q))
        })
        .route("/files", {
            let s = settlement.clone();
            post(move |Form(form)| write_file(s.clone(), form))
        })
        .route(
            "/results/{id}",
            post(move |State(ctx), Path(id), Form(form)| {
                record_result(settlement.clone(), ctx, id, form)
            }),
        )
}

// ---- GET / ----

#[derive(Template)]
#[template(path = "settlement.html")]
struct OverviewPage {
    app: &'static AppInfo,
    notice: Option<Notice>,
    /// Set when the Broker seals with a different key than ours opens.
    key_mismatch: Option<String>,
    rails: Vec<RailCard>,
    /// Submitted instructions waiting for the bank's answer.
    awaiting: Vec<AwaitingRow>,
    batches: Vec<BatchRow>,
    outbox: String,
    /// The nostro check, with a correspondent; why it couldn't be made, if it couldn't.
    nostro: Option<NostroView>,
    nostro_error: Option<String>,
}

/// The nostro accounts at the correspondent, checked against the ledger.
struct NostroView {
    rows: Vec<NostroRow>,
    differences: usize,
    /// The ledger's exchange gain or loss so far, e.g. "+12.34" (USD).
    fx_gain_loss: String,
    truncated: bool,
}

struct NostroRow {
    currency: String,
    balance: String,
    since: String,
    correspondent_moved: String,
    ledger_moved: String,
    waiting: usize,
    /// In words, the first 20.
    differences: Vec<String>,
    more: usize,
}

impl From<crate::reconcile::Reconciliation> for NostroView {
    fn from(r: crate::reconcile::Reconciliation) -> Self {
        const SHOWN: usize = 20;
        let differences = r.differences();
        let gl = r.fx_gain_loss_minor;
        Self {
            differences,
            fx_gain_loss: format!(
                "{}{}",
                if gl > 0 { "+" } else { "" },
                money::format_amount(gl, "USD")
            ),
            truncated: r.truncated,
            rows: r
                .currencies
                .into_iter()
                .map(|c| {
                    let cur = c.currency.clone();
                    NostroRow {
                        balance: c
                            .balance_minor
                            .map(|b| money::format_amount(b, &cur))
                            .unwrap_or_else(|| "not held".into()),
                        since: c
                            .opened_at
                            .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                            .unwrap_or_default(),
                        correspondent_moved: money::format_amount(
                            c.correspondent_moved_minor,
                            &cur,
                        ),
                        ledger_moved: money::format_amount(c.ledger_moved_minor, &cur),
                        waiting: c.waiting,
                        more: c.differences.len().saturating_sub(SHOWN),
                        differences: c
                            .differences
                            .iter()
                            .take(SHOWN)
                            .map(|d| d.describe(&cur))
                            .collect(),
                        currency: cur,
                    }
                })
                .collect(),
        }
    }
}

struct AwaitingRow {
    id: i64,
    kind: &'static str,
    reference: String,
    amount: String,
    currency: String,
    rail: &'static str,
    batch_id: i64,
    /// Its file is in the outbox, so the bank can have answered. (A batch that's only
    /// claimed is still being written.)
    file_written: bool,
    /// Abroad: the correspondent reports the result, and this app records it by itself.
    from_correspondent: bool,
}

impl AwaitingRow {
    fn new(i: Instruction, batches: &[Batch]) -> Self {
        let batch_id = i.batch_id.unwrap_or_default();
        // Older than the batches listed: long since written.
        let file_written = batches
            .iter()
            .find(|b| b.id == batch_id)
            .is_none_or(|b| b.status == BatchStatus::Written);
        Self {
            id: i.id,
            kind: i.kind.as_str(),
            amount: money::format_amount(i.amount_minor, &i.currency),
            currency: i.currency,
            reference: i.reference,
            rail: i.rail.label(),
            batch_id,
            file_written,
            from_correspondent: i.rail.via_correspondent(),
        }
    }
}

struct RailCard {
    rail: Rail,
    label: &'static str,
    format: &'static str,
    pending: i64,
}

struct BatchRow {
    id: i64,
    rail: &'static str,
    status: BatchStatus,
    count: i64,
    totals: String,
    file_name: String,
    /// The first 12 hex digits; the full hash is in the title.
    sha_short: String,
    sha: String,
    error: String,
    created: String,
}

impl From<Batch> for BatchRow {
    fn from(b: Batch) -> Self {
        let sha = b.file_sha256.unwrap_or_default();
        Self {
            id: b.id,
            rail: b.rail.label(),
            status: b.status,
            count: b.instruction_count,
            totals: b
                .totals
                .iter()
                .map(|t| {
                    format!(
                        "{} {}",
                        money::format_amount(t.amount_minor, &t.currency),
                        t.currency
                    )
                })
                .collect::<Vec<_>>()
                .join(" · "),
            file_name: b.file_name.unwrap_or_default(),
            sha_short: sha.chars().take(12).collect(),
            sha,
            error: b.error.unwrap_or_default(),
            created: b.created_at.format("%Y-%m-%d %H:%M").to_string(),
        }
    }
}

#[derive(Deserialize)]
struct OverviewQuery {
    /// Batch written.
    written: Option<i64>,
    /// Batch released after a failure.
    failed: Option<i64>,
    /// Nothing to send on this rail.
    empty: Option<String>,
    /// Sent, but not known whether the correspondent has it: left claimed.
    unsure: Option<i64>,
    /// How many pending instructions the claim left out.
    #[serde(default)]
    skipped: i64,
    /// A bank result was recorded: the instruction, and its new status.
    recorded: Option<i64>,
    to: Option<String>,
}

async fn overview(
    s: Arc<Settlement>,
    ctx: AppContext,
    q: OverviewQuery,
) -> Result<Html<String>, PageError> {
    let overview = s.client.overview().await?;
    let notice = query_notice(&q, &overview.batches);
    page(&s, &ctx, overview, notice).await
}

/// The notice for a redirect back here after a file was written, or a result recorded.
fn query_notice(q: &OverviewQuery, batches: &[Batch]) -> Option<Notice> {
    let skipped = match q.skipped {
        0 => String::new(),
        1 => " 1 instruction was left out (an account changed since it was created) and is still pending.".into(),
        n => format!(" {n} instructions were left out (accounts changed since they were created) and are still pending."),
    };
    let find = |id: i64| batches.iter().find(|b| b.id == id);
    if let (Some(id), Some(Ok(to))) = (
        q.recorded,
        q.to.as_deref().map(str::parse::<InstructionStatus>),
    ) {
        return Some(Notice::info(format!("Instruction #{id} recorded as {to}.")));
    }
    if let Some(id) = q.unsure {
        return Some(Notice::error(format!(
            "Batch #{id} was sent to the correspondent, but it didn't answer, so it isn't known              whether it has the file. The batch stays claimed and isn't sent again: it's              checked with the correspondent every minute and finished once it answers              (written if it has the file, released if not).{skipped}"
        )));
    }
    match (
        q.written,
        q.failed,
        q.empty.as_deref().map(str::parse::<Rail>),
    ) {
        (Some(id), _, _) => find(id).map(|b| {
            Notice::info(format!(
                "Batch #{id}: {} written with {} instruction{}.{skipped}",
                b.file_name.as_deref().unwrap_or("file"),
                b.instruction_count,
                if b.instruction_count == 1 { "" } else { "s" }
            ))
        }),
        (_, Some(id), _) => find(id).map(|b| {
            Notice::error(format!(
                "Batch #{id} couldn't be written: {}. Its instructions are pending again.",
                b.error.as_deref().unwrap_or("unknown error")
            ))
        }),
        (_, _, Some(Ok(rail))) => Some(Notice::info(format!(
            "Nothing to send on {}.{skipped}",
            rail.label()
        ))),
        _ => None,
    }
}

async fn page(
    s: &Settlement,
    ctx: &AppContext,
    overview: common::settlement::Overview,
    notice: Option<Notice>,
) -> Result<Html<String>, PageError> {
    let ours = s.opening_key.sealing_key().key_id_hex();
    let key_mismatch = (overview.seal_key_id != ours).then(|| {
        format!(
            "The Broker seals account numbers with key {} but this app's SEAL_PRIVATE_KEY is              for key {ours}. Files can't be written until they match.",
            overview.seal_key_id
        )
    });
    let awaiting = s
        .client
        .submitted()
        .await?
        .into_iter()
        .map(|i| AwaitingRow::new(i, &overview.batches))
        .collect();
    let rails = Rail::FILED
        .into_iter()
        .map(|rail| RailCard {
            rail,
            label: rail.label(),
            format: rail.file_format(),
            pending: overview.pending_on(rail),
        })
        .collect();
    let (nostro, nostro_error) = match &s.correspondent {
        None => (None, None),
        Some(c) => match crate::reconcile::run_check(s, c).await {
            Ok(r) => (Some(NostroView::from(r)), None),
            Err(e) => (None, Some(e)),
        },
    };
    render(OverviewPage {
        nostro,
        nostro_error,
        app: ctx.app,
        notice,
        key_mismatch,
        rails,
        awaiting,
        batches: overview.batches.into_iter().map(BatchRow::from).collect(),
        outbox: s.outbox.root().display().to_string(),
    })
}

// ---- POST /results/{id} ----

#[derive(Deserialize)]
struct ResultForm {
    status: String,
    /// Sent from a batch page: go back there.
    #[serde(default)]
    batch: String,
}

/// Record the bank's answer for one submitted instruction.
async fn record_result(
    s: Arc<Settlement>,
    ctx: AppContext,
    id: i64,
    form: ResultForm,
) -> Result<Response, PageError> {
    let status: InstructionStatus = form.status.parse().map_err(PageError::BadRequest)?;
    if !matches!(
        status,
        InstructionStatus::Completed | InstructionStatus::Failed
    ) {
        return Err(PageError::BadRequest(
            "A bank result is either completed or failed.".into(),
        ));
    }
    let from_batch = form.batch.trim().parse::<i64>().ok();
    match s.client.record_result(id, status, None, None).await {
        Ok(_) => {
            tracing::info!(instruction_id = id, %status, "bank result recorded");
            let back = match from_batch {
                Some(b) => format!("{}/batches/{b}", common::webapp::base()),
                None => common::webapp::base().to_string(),
            };
            Ok(Redirect::to(&format!("{back}?recorded={id}&to={status}")).into_response())
        }
        // E.g. it was already recorded, or its file isn't written yet: show why.
        Err(BrokerError::Rejected(msg)) if from_batch.is_some() => {
            let b = from_batch.unwrap_or_default();
            let detail = s.client.batch(b).await?;
            Ok(render_batch(
                &ctx,
                detail,
                Some(Notice::error(capitalize(&msg))),
            )?)
        }
        Err(BrokerError::Rejected(msg)) => {
            let overview = s.client.overview().await?;
            let notice = Notice::error(capitalize(&msg));
            Ok(page(&s, &ctx, overview, Some(notice))
                .await?
                .into_response())
        }
        Err(e) => Err(e.into()),
    }
}

// ---- POST /files ----

#[derive(Deserialize)]
struct FileForm {
    rail: String,
}

async fn write_file(s: Arc<Settlement>, form: FileForm) -> Result<Response, PageError> {
    let rail: Rail = form.rail.parse().map_err(PageError::BadRequest)?;
    let claim: Claim = s.client.claim(rail).await?;
    let skipped = claim.skipped.len();
    for sk in &claim.skipped {
        tracing::info!(instruction_id = sk.instruction_id, reason = %sk.reason, "left out of the batch");
    }
    let Some(batch) = claim.batch else {
        return Ok(Redirect::to(&format!(
            "{}?empty={rail}&skipped={skipped}",
            common::webapp::base()
        ))
        .into_response());
    };

    if rail.via_correspondent() && s.correspondent.is_none() {
        let reason = "there's no correspondent bank to send it to (CORRESPONDENT_TOKEN)";
        s.client.release(batch.id, reason).await?;
        return Ok(Redirect::to(&format!(
            "{}?failed={}&skipped={skipped}",
            common::webapp::base(),
            batch.id
        ))
        .into_response());
    }
    match produce(&s, rail, batch.id, claim.items) {
        Ok((name, sha, contents)) => {
            // Payments abroad: the correspondent must take the file, or it was never sent.
            let mut correspondent_file_id = None;
            if let (Some(c), Some(contents)) = (&s.correspondent, contents) {
                match crate::correspondent::send(c, rail, &name, contents).await {
                    Sent::Accepted(id) => correspondent_file_id = Some(id),
                    Sent::Unknown(reason) => {
                        // It may have arrived: releasing the batch could pay it twice.
                        tracing::error!(batch_id = batch.id, %rail, file = %name, %reason, "not known whether the correspondent has the file: the batch stays claimed");
                        return Ok(Redirect::to(&format!(
                            "{}?unsure={}&skipped={skipped}",
                            common::webapp::base(),
                            batch.id
                        ))
                        .into_response());
                    }
                    Sent::Refused(reason) => {
                        tracing::error!(batch_id = batch.id, %rail, %reason, "the correspondent didn't take the file");
                        if let Err(e) = s.outbox.remove(rail, &name) {
                            tracing::warn!(file = %name, "couldn't take the unsent file out of the outbox: {e}");
                        }
                        s.client.release(batch.id, &reason).await?;
                        return Ok(Redirect::to(&format!(
                            "{}?failed={}&skipped={skipped}",
                            common::webapp::base(),
                            batch.id
                        ))
                        .into_response());
                    }
                }
            }
            // The file is in the outbox, so the batch can't be released any more. Retry
            // a few times; if the Broker still can't be told, the batch stays "claimed"
            // on this page and the error is logged with the file name.
            let mut attempt = 0;
            loop {
                attempt += 1;
                match s
                    .client
                    .written(batch.id, &name, &sha, correspondent_file_id.as_deref())
                    .await
                {
                    Ok(_) => break,
                    Err(e) if attempt < 3 => {
                        tracing::warn!(
                            batch_id = batch.id,
                            attempt,
                            "couldn't mark the batch written: {e}"
                        );
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                    Err(e) => {
                        tracing::error!(batch_id = batch.id, file = %name, "file written but the Broker wasn't told: {e}");
                        return Err(e.into());
                    }
                }
            }
            tracing::info!(batch_id = batch.id, %rail, file = %name, "transaction file written");
            if correspondent_file_id.is_some() {
                crate::outbox::taken(&s.outbox, rail, &name);
            }
            Ok(Redirect::to(&format!(
                "{}?written={}&skipped={skipped}",
                common::webapp::base(),
                batch.id
            ))
            .into_response())
        }
        Err(reason) => {
            tracing::error!(batch_id = batch.id, %rail, %reason, "couldn't write the transaction file");
            s.client.release(batch.id, &reason).await?;
            Ok(Redirect::to(&format!(
                "{}?failed={}&skipped={skipped}",
                common::webapp::base(),
                batch.id
            ))
            .into_response())
        }
    }
}

/// Open the numbers, build the file and put it in the outbox. Returns the file's name,
/// its SHA-256 and, for the correspondent, its contents. Errors are safe to store and
/// show: they never include a number.
fn produce(
    s: &Settlement,
    rail: Rail,
    batch_id: i64,
    items: Vec<SettlementItem>,
) -> Result<(String, String, Option<Zeroizing<String>>), String> {
    // Each number opens only with the reference it was sealed under: usually the
    // account's own, a biller's linked bank account's, or an old ACC- one not yet re-sealed.
    let open = |p: common::settlement::SettlementParty| -> Result<OpenedParty, String> {
        let number = s
            .opening_key
            .open_base64(&p.sealed_ref, &p.number_sealed)
            .map_err(|e| format!("account {}: {e}", p.account_ref))?;
        let customer_number = p
            .customer_number_sealed
            .as_deref()
            .map(|sealed| s.opening_key.open_base64(&p.account_ref, sealed))
            .transpose()
            .map_err(|e| format!("biller {}: {e}", p.account_ref))?;
        Ok(OpenedParty {
            party: p,
            number,
            customer_number,
        })
    };
    // A check: the Bank writes it from its own account to the biller's address, so
    // neither side's account number is needed (or opened); only the customer's number
    // with the biller, for the memo line.
    let for_check = |p: common::settlement::SettlementParty| -> Result<OpenedParty, String> {
        let customer_number = p
            .customer_number_sealed
            .as_deref()
            .map(|sealed| s.opening_key.open_base64(&p.account_ref, sealed))
            .transpose()
            .map_err(|e| format!("bill {}: {e}", p.account_ref))?;
        Ok(OpenedParty {
            party: p,
            number: common::sensitive::Sensitive::new(""),
            customer_number,
        })
    };
    let opened = items
        .into_iter()
        .map(|item| {
            if rail == Rail::Check {
                return Ok(OpenedItem {
                    debtor: for_check(item.debtor)?,
                    creditor: for_check(item.creditor)?,
                    instruction: item.instruction,
                });
            }
            // Abroad from one of the Bank's own accounts: its nostro at the correspondent
            // pays, so the customer's account number isn't needed (or opened).
            let own = files::own_account(rail, &s.originator, &item.instruction.currency);
            let debtor = match own {
                Some(own) if item.debtor.kind.family() == AccountFamily::Bank => own,
                _ => open(item.debtor)?,
            };
            Ok(OpenedItem {
                debtor,
                creditor: open(item.creditor)?,
                instruction: item.instruction,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;

    let file = files::build(rail, batch_id, &opened, &s.originator, Utc::now())?;
    // `opened` (and with it every plain-text number) is wiped when it goes out of scope;
    // so is `file` once it's written.
    drop(opened);
    let sha = s
        .outbox
        .write(rail, &file)
        .map_err(|e| format!("writing {} failed: {e}", file.name))?;
    let contents = rail.via_correspondent().then_some(file.contents);
    Ok((file.name, sha, contents))
}

// ---- GET /batches/{id} ----

#[derive(Template)]
#[template(path = "batch.html")]
struct BatchPage {
    app: &'static AppInfo,
    notice: Option<Notice>,
    batch: BatchRow,
    /// Sent to the correspondent: its id for the file.
    correspondent_file_id: String,
    entries: Vec<EntryRow>,
    /// Each entry's result can be recorded here (its file is written, and it isn't
    /// abroad, where the correspondent reports).
    can_record: bool,
    /// Bacs, SEPA or wire: the correspondent reports each result.
    abroad: bool,
}

struct EntryRow {
    id: i64,
    kind: &'static str,
    reference: String,
    from: String,
    to: String,
    amount: String,
    currency: String,
    /// Abroad: "for 100.00 USD + 5.00 USD fee at 0.7821".
    fx_note: String,
    status: InstructionStatus,
    failure_reason: String,
    awaiting: bool,
}

#[derive(Deserialize)]
struct BatchQuery {
    recorded: Option<i64>,
    to: Option<String>,
}

async fn batch_page(
    s: Arc<Settlement>,
    ctx: AppContext,
    id: i64,
    q: BatchQuery,
) -> Result<Response, PageError> {
    let detail = match s.client.batch(id).await {
        Ok(d) => d,
        Err(BrokerError::NotFound) => {
            return Err(PageError::NotFound);
        }
        Err(e) => return Err(e.into()),
    };
    // Named from the batch, not echoed from the URL.
    let notice = q.recorded.and_then(|r| {
        let e = detail.entries.iter().find(|e| e.instruction.id == r)?;
        let to = q.to.as_deref().unwrap_or_default();
        (e.instruction.status.as_str() == to)
            .then(|| Notice::info(format!("Instruction #{r} is now {to}.")))
    });
    render_batch(&ctx, detail, notice)
}

fn render_batch(
    ctx: &AppContext,
    detail: BatchDetail,
    notice: Option<Notice>,
) -> Result<Response, PageError> {
    let written = detail.batch.status == BatchStatus::Written;
    let abroad = detail.batch.rail.via_correspondent();
    let correspondent_file_id = detail
        .batch
        .correspondent_file_id
        .clone()
        .unwrap_or_default();
    let entries = detail
        .entries
        .into_iter()
        .map(|e| {
            let i = e.instruction;
            EntryRow {
                id: i.id,
                kind: i.kind.as_str(),
                fx_note: i
                    .fx
                    .as_ref()
                    .map(|f| {
                        format!(
                            "for {} {}{} at {}",
                            money::format_amount(f.source_amount_minor, &f.source_currency),
                            f.source_currency,
                            if f.fee_minor > 0 {
                                format!(
                                    " + {} {} fee",
                                    money::format_amount(f.fee_minor, &f.source_currency),
                                    f.source_currency
                                )
                            } else {
                                String::new()
                            },
                            f.rate
                        )
                    })
                    .unwrap_or_default(),
                amount: money::format_amount(i.amount_minor, &i.currency),
                currency: i.currency,
                reference: i.reference,
                from: e.debtor,
                to: e.creditor,
                awaiting: i.status == InstructionStatus::Submitted,
                failure_reason: i.failure_reason.unwrap_or_default(),
                status: i.status,
            }
        })
        .collect();
    let status = if notice.as_ref().is_some_and(|n| n.is_error) {
        axum::http::StatusCode::BAD_REQUEST
    } else {
        axum::http::StatusCode::OK
    };
    let page = render(BatchPage {
        app: ctx.app,
        notice,
        batch: BatchRow::from(detail.batch),
        correspondent_file_id,
        entries,
        can_record: written && !abroad,
        abroad,
    })?;
    Ok((status, page).into_response())
}
