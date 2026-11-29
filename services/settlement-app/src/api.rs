//! The Settlement JSON API, for the React frontend (under `/money/settlement/api`; admins
//! only, like the pages):
//!
//! | Method | Path                    | What                                                  |
//! |--------|-------------------------|-------------------------------------------------------|
//! | GET    | `/overview`             | The rails, what awaits the bank, the batches, the nostro check ([`SettlementOverview`]) |
//! | POST   | `/files`                | `{rail}`: write that rail's file → [`FileWritten`]     |
//! | POST   | `/results/{id}`         | `{status}`: `completed` or `failed` → `Done`           |
//! | GET    | `/batches/{id}`         | One batch and its entries, masked ([`SettlementBatch`]) |
//! | POST   | `/batches/{id}/finish`  | `{action, reason, confirmed}`: finish another outbox's batch by hand (`finish.rs`) → `Done` |
//!
//! The same steps and words as the pages (see [`crate::pages`]). File contents and
//! account numbers are never sent: names, counts, totals, hashes and masked accounts.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::Path,
    routing::{get, post},
};
use common::{
    broker::BrokerError,
    instructions::Rail,
    webapi::{ApiError, Done},
    webapp::{AppContext, PageError},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use common::settlement::FinishAction;

use crate::finish;
use crate::pages::{
    self, AwaitingRow, BatchRow, EntryRow, NostroRow, NostroView, RailCard, Settlement,
};

pub fn routes(settlement: Arc<Settlement>) -> Router<AppContext> {
    let (s1, s2, s3, s4) = (
        settlement.clone(),
        settlement.clone(),
        settlement.clone(),
        settlement.clone(),
    );
    Router::new()
        .route("/overview", get(move || overview(s1.clone())))
        .route("/files", post(move |Json(f)| write_file(s2.clone(), f)))
        .route(
            "/results/{id}",
            post(move |Path(id), Json(f)| record_result(s3.clone(), id, f)),
        )
        .route("/batches/{id}", get(move |Path(id)| batch(s4.clone(), id)))
        .route(
            "/batches/{id}/finish",
            post(move |Path(id), Json(f)| finish_by_hand(settlement.clone(), id, f)),
        )
}

/// `GET /money/settlement/api/overview`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct SettlementOverview {
    /// Set when the Broker seals with a different key than this app opens: no file can
    /// be written until they match.
    pub key_mismatch: Option<String>,
    /// A key rotation under way, or finished with retired keys still configured.
    pub rotation: Option<String>,
    pub rails: Vec<SettlementRail>,
    /// Submitted instructions waiting for the bank's answer (the latest 200).
    pub awaiting: Vec<Awaiting>,
    pub batches: Vec<SettlementBatchRow>,
    /// Where files are written.
    pub outbox: String,
    /// With a correspondent: its statement checked against the ledger.
    pub nostro: Option<Nostro>,
    /// Why the nostro check couldn't be made.
    pub nostro_error: Option<String>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct SettlementRail {
    /// "ach": what to send to write its file.
    pub rail: String,
    pub label: String,
    /// "NACHA", "Bacs Standard 18", …
    pub format: String,
    pub pending: i32,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Awaiting {
    pub id: String,
    pub kind: String,
    pub reference: String,
    pub amount: String,
    pub currency: String,
    pub rail: String,
    pub batch_id: String,
    /// Its file is in the outbox, so the bank can have answered.
    pub file_written: bool,
    /// Abroad: the correspondent reports, and this app records it by itself.
    pub from_correspondent: bool,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct SettlementBatchRow {
    pub id: String,
    pub rail: String,
    /// "claimed", "written" or "released".
    pub status: String,
    pub count: i32,
    /// "100.00 USD · 50.00 GBP".
    pub totals: String,
    pub file_name: String,
    pub sha: String,
    /// Its first 12 hex digits.
    pub sha_short: String,
    /// Why it was released.
    pub error: String,
    /// "2026-11-29 10:00" (UTC).
    pub created: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Nostro {
    pub rows: Vec<NostroCurrency>,
    pub differences: i32,
    /// "+12.34" (USD).
    pub fx_gain_loss: String,
    /// The ledger had more lines than it sends: the check is incomplete.
    pub truncated: bool,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct NostroCurrency {
    pub currency: String,
    pub balance: String,
    pub since: String,
    pub correspondent_moved: String,
    pub ledger_moved: String,
    /// Paid, but the result isn't recorded yet.
    pub waiting: i32,
    /// In words, the first 20.
    pub differences: Vec<String>,
    /// How many more there are.
    pub more: i32,
}

/// `POST /money/settlement/api/files`: what happened, in the page's words. Not every
/// outcome is good news (a released batch, say), so it says which.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct FileWritten {
    pub message: String,
    pub is_error: bool,
    /// The batch it made, if it made one.
    pub batch_id: Option<String>,
}

/// `GET /money/settlement/api/batches/{id}`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct SettlementBatch {
    pub batch: SettlementBatchRow,
    /// Its id at the correspondent, when it was sent there.
    pub correspondent_file_id: String,
    pub entries: Vec<BatchEntry>,
    /// Each entry's result may be recorded here (its file is written, and it isn't
    /// abroad, where the correspondent reports).
    pub can_record: bool,
    pub abroad: bool,
    /// Claimed by another outbox: what an admin may do to finish it by hand.
    pub finish: Option<FinishOptions>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct BatchEntry {
    pub id: String,
    pub kind: String,
    pub reference: String,
    /// Masked, as everywhere.
    pub from: String,
    pub to: String,
    pub amount: String,
    pub currency: String,
    /// Abroad: "for 100.00 USD + 5.00 USD fee at 0.7821".
    pub fx_note: String,
    pub status: String,
    pub failure_reason: String,
    /// Submitted, waiting for the bank.
    pub awaiting: bool,
}

impl From<RailCard> for SettlementRail {
    fn from(r: RailCard) -> Self {
        Self {
            rail: r.rail.to_string(),
            label: r.label.into(),
            format: r.format.into(),
            pending: r.pending as i32,
        }
    }
}

impl From<AwaitingRow> for Awaiting {
    fn from(a: AwaitingRow) -> Self {
        Self {
            id: a.id.to_string(),
            kind: a.kind.into(),
            reference: a.reference,
            amount: a.amount,
            currency: a.currency,
            rail: a.rail.into(),
            batch_id: a.batch_id.to_string(),
            file_written: a.file_written,
            from_correspondent: a.from_correspondent,
        }
    }
}

impl From<BatchRow> for SettlementBatchRow {
    fn from(b: BatchRow) -> Self {
        Self {
            id: b.id.to_string(),
            rail: b.rail.into(),
            status: b.status.as_str().into(),
            count: b.count as i32,
            totals: b.totals,
            file_name: b.file_name,
            sha: b.sha,
            sha_short: b.sha_short,
            error: b.error,
            created: b.created,
        }
    }
}

impl From<NostroRow> for NostroCurrency {
    fn from(r: NostroRow) -> Self {
        Self {
            currency: r.currency,
            balance: r.balance,
            since: r.since,
            correspondent_moved: r.correspondent_moved,
            ledger_moved: r.ledger_moved,
            waiting: r.waiting as i32,
            differences: r.differences,
            more: r.more as i32,
        }
    }
}

impl From<NostroView> for Nostro {
    fn from(n: NostroView) -> Self {
        Self {
            rows: n.rows.into_iter().map(NostroCurrency::from).collect(),
            differences: n.differences as i32,
            fx_gain_loss: n.fx_gain_loss,
            truncated: n.truncated,
        }
    }
}

impl From<EntryRow> for BatchEntry {
    fn from(e: EntryRow) -> Self {
        Self {
            id: e.id.to_string(),
            kind: e.kind.into(),
            reference: e.reference,
            from: e.from,
            to: e.to,
            amount: e.amount,
            currency: e.currency,
            fx_note: e.fx_note,
            status: e.status.as_str().into(),
            failure_reason: e.failure_reason,
            awaiting: e.awaiting,
        }
    }
}

async fn overview(s: Arc<Settlement>) -> Result<Json<SettlementOverview>, ApiError> {
    let overview = s.client.overview().await?;
    let v = pages::overview_view(&s, overview).await?;
    Ok(Json(SettlementOverview {
        key_mismatch: v.key_mismatch,
        rotation: v.rotation,
        rails: v.rails.into_iter().map(SettlementRail::from).collect(),
        awaiting: v.awaiting.into_iter().map(Awaiting::from).collect(),
        batches: v
            .batches
            .into_iter()
            .map(SettlementBatchRow::from)
            .collect(),
        outbox: v.outbox,
        nostro: v.nostro.map(Nostro::from),
        nostro_error: v.nostro_error,
    }))
}

#[derive(Deserialize)]
struct FileForm {
    rail: String,
}

async fn write_file(s: Arc<Settlement>, form: FileForm) -> Result<Json<FileWritten>, ApiError> {
    let rail: Rail = form.rail.parse().map_err(PageError::BadRequest)?;
    let written = pages::write_step(&s, rail).await?;
    // Said from the batch as the Broker now has it.
    let batches = s.client.overview().await?.batches;
    let notice = pages::query_notice(&written.as_query(), &batches);
    let (message, is_error) = match notice {
        Some(n) => (n.text, n.is_error),
        None => ("Done.".to_string(), false),
    };
    Ok(Json(FileWritten {
        message,
        is_error,
        batch_id: written.batch_id().map(|id| id.to_string()),
    }))
}

#[derive(Deserialize)]
struct ResultForm {
    status: String,
}

async fn record_result(
    s: Arc<Settlement>,
    id: i64,
    form: ResultForm,
) -> Result<Json<Done>, ApiError> {
    match pages::record_step(&s, id, &form.status).await? {
        Ok(status) => Ok(Json(Done {
            message: format!("Instruction #{id} recorded as {status}."),
            id: id.to_string(),
        })),
        Err(why) => Err(PageError::BadRequest(why).into()),
    }
}

async fn batch(s: Arc<Settlement>, id: i64) -> Result<Json<SettlementBatch>, ApiError> {
    let detail = match s.client.batch(id).await {
        Ok(d) => d,
        Err(BrokerError::NotFound) => return Err(PageError::NotFound.into()),
        Err(e) => return Err(e.into()),
    };
    let finish = finish::options_for(&s, &detail.batch)
        .await
        .map(FinishOptions::from);
    let v = pages::batch_view(detail);
    Ok(Json(SettlementBatch {
        batch: v.batch.into(),
        correspondent_file_id: v.correspondent_file_id,
        entries: v.entries.into_iter().map(BatchEntry::from).collect(),
        can_record: v.can_record,
        abroad: v.abroad,
        finish,
    }))
}

/// Another outbox's batch, which an admin may finish by hand (see `finish.rs`).
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct FinishOptions {
    pub claimed_by: String,
    pub can_release: bool,
    pub can_write: bool,
    /// ACH, checks: the admin must confirm they checked whether the file was sent.
    pub needs_confirm: bool,
    /// Abroad: the file the correspondent has for it ("" if none).
    pub found_file: String,
    pub note: String,
}

impl From<finish::Options> for FinishOptions {
    fn from(o: finish::Options) -> Self {
        Self {
            claimed_by: o.claimed_by,
            can_release: o.release,
            can_write: o.written,
            needs_confirm: o.needs_confirm,
            found_file: o.found.map(|f| f.file_name).unwrap_or_default(),
            note: o.note,
        }
    }
}

#[derive(Deserialize)]
struct FinishForm {
    /// "release" or "written".
    action: String,
    reason: String,
    #[serde(default)]
    confirmed: bool,
}

async fn finish_by_hand(
    s: Arc<Settlement>,
    id: i64,
    form: FinishForm,
) -> Result<Json<Done>, ApiError> {
    let action = match form.action.as_str() {
        "release" => FinishAction::Release,
        "written" => FinishAction::Written,
        _ => return Err(PageError::BadRequest("action must be release or written".into()).into()),
    };
    let detail = match s.client.batch(id).await {
        Ok(d) => d,
        Err(BrokerError::NotFound) => return Err(PageError::NotFound.into()),
        Err(e) => return Err(e.into()),
    };
    // Worked out again (the correspondent asked again), not taken from the page.
    let Some(options) = finish::options_for(&s, &detail.batch).await else {
        return Err(PageError::BadRequest(format!(
            "Batch #{id} isn't one to finish by hand: it isn't claimed by another outbox."
        ))
        .into());
    };
    let body = finish::request(&options, action, &form.reason, form.confirmed)
        .map_err(PageError::BadRequest)?;
    let batch = s.client.finish(id, &body).await?;
    Ok(Json(Done {
        message: match action {
            FinishAction::Release => {
                format!("Batch #{id} released by hand: its instructions are pending again.")
            }
            FinishAction::Written => format!("Batch #{id} marked written by hand."),
        },
        id: batch.id.to_string(),
    }))
}
