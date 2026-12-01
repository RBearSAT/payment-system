//! What the Settlement page shows and does, for its API ([`crate::api`]; the React
//! frontend draws the page): each rail's pending count, what awaits the bank, the
//! batches and the nostro check; writing a rail's file; recording the bank's answer; one
//! batch's entries.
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
//! Only file names, counts, totals and hashes are shown, never a file's contents.

use common::accounts::AccountFamily;

use crate::correspondent::Sent;

use chrono::Utc;
use common::{
    broker::BrokerError,
    instructions::{Instruction, InstructionStatus, Rail},
    money,
    settlement::{Batch, BatchDetail, BatchStatus, Claim, SettlementItem},
    webapp::{Notice, PageError, capitalize},
};
use sealing::OpeningKey;
use zeroize::Zeroizing;

use crate::{
    client::SettlementClient,
    files::{self, OpenedItem, OpenedParty, Originator},
    outbox::Outbox,
};

/// Everything the Settlement pages need besides the shared app context.
pub struct Settlement {
    pub client: SettlementClient,
    /// Opens every number: with the current key, or a retired one during a rotation.
    pub opening_key: OpeningKey,
    /// Only during a fingerprint rotation: the Broker's new key and the retired one.
    pub fingerprints: Option<sealing::Fingerprinter>,
    pub outbox: Outbox,
    pub originator: Originator,
    /// Where Bacs, SEPA and wire files go (`None`: those rails can't be sent).
    pub correspondent: Option<common::correspondent::CorrespondentClient>,
    /// Checks that what a claim hands over is as the Broker wrote it (`BINDING_KEY`).
    pub binder: sealing::Binder,
}

// ---- GET / ----

/// What the Settlement page shows, for the page and the API.
pub(crate) struct OverviewView {
    /// Set when the Broker seals with a key this app can't open.
    pub(crate) key_mismatch: Option<String>,
    /// A key rotation under way, or finished with retired keys still configured.
    pub(crate) rotation: Option<String>,
    pub(crate) rails: Vec<RailCard>,
    /// Submitted instructions waiting for the bank's answer.
    pub(crate) awaiting: Vec<AwaitingRow>,
    pub(crate) batches: Vec<BatchRow>,
    pub(crate) outbox: String,
    /// The nostro check, with a correspondent; why it couldn't be made, if it couldn't.
    pub(crate) nostro: Option<NostroView>,
    pub(crate) nostro_error: Option<String>,
}

/// The nostro accounts at the correspondent, checked against the ledger.
pub(crate) struct NostroView {
    pub(crate) rows: Vec<NostroRow>,
    pub(crate) differences: usize,
    /// The ledger's exchange gain or loss so far, e.g. "+12.34" (USD).
    pub(crate) fx_gain_loss: String,
    pub(crate) truncated: bool,
}

pub(crate) struct NostroRow {
    pub(crate) currency: String,
    pub(crate) balance: String,
    pub(crate) since: String,
    pub(crate) correspondent_moved: String,
    pub(crate) ledger_moved: String,
    pub(crate) waiting: usize,
    /// In words, the first 20.
    pub(crate) differences: Vec<String>,
    pub(crate) more: usize,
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

pub(crate) struct AwaitingRow {
    pub(crate) id: i64,
    pub(crate) kind: &'static str,
    pub(crate) reference: String,
    pub(crate) amount: String,
    pub(crate) currency: String,
    pub(crate) rail: &'static str,
    pub(crate) batch_id: i64,
    /// Its file is in the outbox, so the bank can have answered. (A batch that's only
    /// claimed is still being written.)
    pub(crate) file_written: bool,
    /// Abroad: the correspondent reports the result, and this app records it by itself.
    pub(crate) from_correspondent: bool,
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

pub(crate) struct RailCard {
    pub(crate) rail: Rail,
    pub(crate) label: &'static str,
    pub(crate) format: &'static str,
    pub(crate) pending: i64,
}

pub(crate) struct BatchRow {
    pub(crate) id: i64,
    pub(crate) rail: &'static str,
    pub(crate) status: BatchStatus,
    pub(crate) count: i64,
    pub(crate) totals: String,
    pub(crate) file_name: String,
    /// The first 12 hex digits; the full hash is in the title.
    pub(crate) sha_short: String,
    pub(crate) sha: String,
    pub(crate) error: String,
    pub(crate) created: String,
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

#[derive(Default)]
pub(crate) struct OverviewQuery {
    /// Batch written.
    written: Option<i64>,
    /// Batch released after a failure.
    failed: Option<i64>,
    /// Nothing to send on this rail.
    empty: Option<String>,
    /// Sent, but not known whether the correspondent has it: left claimed.
    unsure: Option<i64>,
    /// How many pending instructions the claim left out.
    skipped: i64,
    /// A bank result was recorded: the instruction, and its new status.
    recorded: Option<i64>,
    to: Option<String>,
}

/// The notice for a redirect back here after a file was written, or a result recorded.
pub(crate) fn query_notice(q: &OverviewQuery, batches: &[Batch]) -> Option<Notice> {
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
            "Batch #{id} was sent to the correspondent, but it didn't answer, so it isn't known \
             whether it has the file. The batch stays claimed and isn't sent again: it's \
             checked with the correspondent every minute and finished once it answers \
             (written if it has the file, released if not).{skipped}"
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

/// What the page says about a key rotation (see rotate.rs), if anything.
async fn rotation_notice(s: &Settlement, broker_seal_key: &str) -> Option<String> {
    let retired = !s.opening_key.retired_key_ids().is_empty()
        || s.fingerprints
            .as_ref()
            .is_some_and(|f| !f.retired_key_ids().is_empty());
    if broker_seal_key != s.opening_key.sealing_key().key_id_hex() {
        // The Broker behind (it has a key this app has retired): say so. Ahead (a key
        // this app doesn't hold): that's the key mismatch, said already.
        return s
            .opening_key
            .retired_key_ids()
            .iter()
            .any(|k| k == broker_seal_key)
            .then(|| {
                format!(
                    "Key rotation: the Broker still seals with the retired key {broker_seal_key}. \
                     Give it the new SEAL_PUBLIC_KEY."
                )
            });
    }
    let list = match s.client.rotation_list().await {
        Ok(list) => list,
        Err(e) => return retired.then(|| format!("Key rotation: can't ask the Broker ({e}).")),
    };
    if list.recover {
        return Some(format!(
            "Fingerprint key {} is lost: no account can be added until an admin runs \
             `settlement-app recover-fingerprints` with the Broker's FINGERPRINT_KEY \
             (README: Recovering a lost fingerprint key).",
            list.fingerprint_active
        ));
    }
    let moving = list.fingerprints_move();
    if list.items.is_empty() && !moving {
        return retired.then(|| {
            "Key rotation finished: every number and fingerprint uses the current keys. \
             SEAL_PRIVATE_KEY_OLD and FINGERPRINT_KEY_OLD can be removed once the outbox's \
             files are sealed again (at start-up, and every hour)."
                .to_string()
        });
    }
    let reseal = list.items.iter().filter(|i| i.reseal).count();
    let mut parts = vec![format!("{reseal} sealed numbers still use a retired key")];
    if moving {
        parts.push(format!(
            "fingerprints move from key {} to {}",
            list.fingerprint_active, list.fingerprint_key
        ));
    }
    Some(format!(
        "Key rotation under way: {}. This app does it in the background.",
        parts.join("; ")
    ))
}

/// The page's parts: the rails, what's awaiting the bank, the batches, the nostro check.
pub(crate) async fn overview_view(
    s: &Settlement,
    overview: common::settlement::Overview,
) -> Result<OverviewView, PageError> {
    let ours = s.opening_key.sealing_key().key_id_hex();
    let retired = s.opening_key.retired_key_ids();
    let key_mismatch = (overview.seal_key_id != ours && !retired.contains(&overview.seal_key_id))
        .then(|| {
            format!(
                "The Broker seals account numbers with key {} but this app's SEAL_PRIVATE_KEY is \
                 for key {ours}. Files can't be written until they match.",
                overview.seal_key_id
            )
        });
    let rotation = rotation_notice(s, &overview.seal_key_id).await;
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
    Ok(OverviewView {
        nostro,
        nostro_error,
        key_mismatch,
        rotation,
        rails,
        awaiting,
        batches: overview.batches.into_iter().map(BatchRow::from).collect(),
        outbox: s.outbox.root().display().to_string(),
    })
}

// ---- POST /results/{id} ----

/// Record the bank's answer (`completed` or `failed`) for instruction `id`: its new
/// status, or `Err(why)` when the Broker refuses it (already recorded, say, or its file
/// isn't written yet).
pub(crate) async fn record_step(
    s: &Settlement,
    id: i64,
    status: &str,
) -> Result<Result<InstructionStatus, String>, PageError> {
    let status: InstructionStatus = status.parse().map_err(PageError::BadRequest)?;
    if !matches!(
        status,
        InstructionStatus::Completed | InstructionStatus::Failed
    ) {
        return Err(PageError::BadRequest(
            "A bank result is either completed or failed.".into(),
        ));
    }
    match s.client.record_result(id, status, None, None).await {
        Ok(_) => {
            tracing::info!(instruction_id = id, %status, "bank result recorded");
            Ok(Ok(status))
        }
        Err(BrokerError::Rejected(msg)) => Ok(Err(capitalize(&msg))),
        Err(e) => Err(e.into()),
    }
}

// ---- POST /files ----

/// How writing a file went, as the overview's query says it (see [`query_notice`]).
pub(crate) struct Written {
    rail: Rail,
    outcome: Outcome,
    /// Pending instructions the claim left out.
    skipped: usize,
}

enum Outcome {
    Written(i64),
    Failed(i64),
    Unsure(i64),
    Empty,
}

impl Written {
    /// The overview's query for it, to say it in the same words.
    pub(crate) fn as_query(&self) -> OverviewQuery {
        let mut q = OverviewQuery {
            skipped: self.skipped as i64,
            ..Default::default()
        };
        match self.outcome {
            Outcome::Written(id) => q.written = Some(id),
            Outcome::Failed(id) => q.failed = Some(id),
            Outcome::Unsure(id) => q.unsure = Some(id),
            Outcome::Empty => q.empty = Some(self.rail.to_string()),
        }
        q
    }

    pub(crate) fn batch_id(&self) -> Option<i64> {
        match self.outcome {
            Outcome::Written(id) | Outcome::Failed(id) | Outcome::Unsure(id) => Some(id),
            Outcome::Empty => None,
        }
    }
}

/// Claim what's pending on `rail`, write its file (and send it, abroad), and tell the
/// Broker.
pub(crate) async fn write_step(s: &Settlement, rail: Rail) -> Result<Written, PageError> {
    let claim: Claim = s.client.claim(rail).await?;
    let skipped = claim.skipped.len();
    for sk in &claim.skipped {
        tracing::info!(instruction_id = sk.instruction_id, reason = %sk.reason, "left out of the batch");
    }
    let Some(batch) = claim.batch else {
        return Ok(Written {
            rail,
            outcome: Outcome::Empty,
            skipped,
        });
    };

    // The Broker left out anything whose bindings don't check; check again here, so no
    // file is written from details changed in the database since (see bindings.rs).
    if let Some(what) = claim
        .items
        .iter()
        .find_map(|i| s.binder.check_item(i).err())
    {
        tracing::error!(batch_id = batch.id, %rail, "not written: {what} isn't as the Broker wrote it");
        let reason = format!("{what} isn't as the Broker wrote it (its binding doesn't check)");
        s.client.release(batch.id, &reason).await?;
        return Ok(Written {
            rail,
            outcome: Outcome::Failed(batch.id),
            skipped,
        });
    }
    if rail.via_correspondent() && s.correspondent.is_none() {
        let reason = "there's no correspondent bank to send it to (CORRESPONDENT_TOKEN)";
        s.client.release(batch.id, reason).await?;
        return Ok(Written {
            rail,
            outcome: Outcome::Failed(batch.id),
            skipped,
        });
    }
    match produce(s, rail, batch.id, claim.items) {
        Ok((name, sha, contents)) => {
            // Payments abroad: the correspondent must take the file, or it was never sent.
            let mut correspondent_file_id = None;
            if let (Some(c), Some(contents)) = (&s.correspondent, contents) {
                match crate::correspondent::send(c, rail, &name, contents).await {
                    Sent::Accepted(id) => correspondent_file_id = Some(id),
                    Sent::Unknown(reason) => {
                        // It may have arrived: releasing the batch could pay it twice.
                        tracing::error!(batch_id = batch.id, %rail, file = %name, %reason, "not known whether the correspondent has the file: the batch stays claimed");
                        return Ok(Written {
                            rail,
                            outcome: Outcome::Unsure(batch.id),
                            skipped,
                        });
                    }
                    Sent::Refused(reason) => {
                        tracing::error!(batch_id = batch.id, %rail, %reason, "the correspondent didn't take the file");
                        if let Err(e) = s.outbox.remove(rail, &name) {
                            tracing::warn!(file = %name, "couldn't take the unsent file out of the outbox: {e}");
                        }
                        s.client.release(batch.id, &reason).await?;
                        return Ok(Written {
                            rail,
                            outcome: Outcome::Failed(batch.id),
                            skipped,
                        });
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
            Ok(Written {
                rail,
                outcome: Outcome::Written(batch.id),
                skipped,
            })
        }
        Err(reason) => {
            tracing::error!(batch_id = batch.id, %rail, %reason, "couldn't write the transaction file");
            s.client.release(batch.id, &reason).await?;
            Ok(Written {
                rail,
                outcome: Outcome::Failed(batch.id),
                skipped,
            })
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

pub(crate) struct EntryRow {
    pub(crate) id: i64,
    pub(crate) kind: &'static str,
    pub(crate) reference: String,
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) amount: String,
    pub(crate) currency: String,
    /// Abroad: "for 100.00 USD + 5.00 USD fee at 0.7821".
    pub(crate) fx_note: String,
    pub(crate) status: InstructionStatus,
    pub(crate) failure_reason: String,
    pub(crate) awaiting: bool,
}

/// One batch, as its page shows it.
pub(crate) struct BatchView {
    pub(crate) batch: BatchRow,
    pub(crate) correspondent_file_id: String,
    pub(crate) entries: Vec<EntryRow>,
    pub(crate) can_record: bool,
    pub(crate) abroad: bool,
}

pub(crate) fn batch_view(detail: BatchDetail) -> BatchView {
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
    BatchView {
        batch: BatchRow::from(detail.batch),
        correspondent_file_id,
        entries,
        can_record: written && !abroad,
        abroad,
    }
}
