//! Sending files to the correspondent bank, and recording what it says happened.
//!
//! Bacs, SEPA and wire files are uploaded once they're in the outbox. The correspondent
//! checks the file and either takes it (its id is kept on the batch) or refuses it, and
//! then the batch is released: its instructions go back to pending, and the file is taken
//! out of the outbox, since it was never sent. An upload that can't get an answer is tried
//! again (the correspondent gives the same file the same id, so nothing is paid twice).
//!
//! **An upload with no answer may still have arrived**, so before the batch is released
//! the correspondent is asked whether it has a file by that name (`GET /files?name=`).
//! Only a "no" releases it. If even that gets no answer, the batch is left claimed, with
//! its file in the outbox, and `recover` settles it later: releasing it then could send
//! the same payments again in a new file. (`recover` also finishes batches a crash left
//! claimed.)
//!
//! [`poll`] runs every `CORRESPONDENT_POLL_SECONDS` (15 by default): for each batch the
//! correspondent has whose instructions are still submitted, it asks for the results and,
//! once they're in, records each one at the Broker, with the reason for a failure.

use std::{collections::HashSet, sync::Arc, time::Duration};

use common::{
    broker::BrokerError,
    correspondent::{CorrespondentClient, CorrespondentError, FileStatus, FileUpload},
    instructions::{InstructionStatus, Rail},
    settlement::BatchStatus,
};
use zeroize::Zeroizing;

use crate::pages::Settlement;

const UPLOAD_ATTEMPTS: u32 = 3;

/// What became of an upload. Reasons are safe to store: no numbers.
#[derive(Debug, PartialEq, Eq)]
pub enum Sent {
    /// The correspondent has it: its id for the file.
    Accepted(String),
    /// It refused it, or says it never got it: the batch can be released.
    Refused(String),
    /// It may or may not have it: the batch must stay claimed until that's known.
    Unknown(String),
}

/// Upload a written file, and if no answer comes, ask whether it arrived anyway.
pub async fn send(
    c: &CorrespondentClient,
    rail: Rail,
    file_name: &str,
    contents: Zeroizing<String>,
) -> Sent {
    match upload(c, rail, file_name, contents).await {
        Ok(id) => Sent::Accepted(id),
        Err(CorrespondentError::Refused(reason)) => {
            Sent::Refused(format!("the correspondent refused the file: {reason}"))
        }
        Err(lost @ CorrespondentError::Unavailable(_)) => {
            tracing::warn!(file = %file_name, "no answer to the upload: asking whether it arrived");
            ask(c, file_name, &lost).await
        }
    }
}

/// Whether the correspondent has `file_name`, after an upload that got no answer.
async fn ask(c: &CorrespondentClient, file_name: &str, lost: &CorrespondentError) -> Sent {
    let mut attempt = 0;
    loop {
        attempt += 1;
        match c.find(file_name).await {
            Ok(Some(accepted)) => {
                tracing::info!(file = %file_name, correspondent_file = %accepted.file_id, "the correspondent had it after all");
                return Sent::Accepted(accepted.file_id);
            }
            Ok(None) => return Sent::Refused(format!("{lost}; it never got the file")),
            Err(e) if attempt >= UPLOAD_ATTEMPTS => {
                return Sent::Unknown(format!(
                    "{lost}, and whether it has the file isn't known ({e})"
                ));
            }
            Err(e) => {
                tracing::warn!(file = %file_name, attempt, "couldn't ask about the file: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// The upload itself, tried [`UPLOAD_ATTEMPTS`] times while unreachable.
async fn upload(
    c: &CorrespondentClient,
    rail: Rail,
    file_name: &str,
    contents: Zeroizing<String>,
) -> Result<String, CorrespondentError> {
    let upload = FileUpload {
        rail,
        file_name: file_name.to_string(),
        contents,
    };
    let mut attempt = 0;
    loop {
        attempt += 1;
        match c.upload(&upload).await {
            Ok(accepted) => {
                tracing::info!(file = %file_name, correspondent_file = %accepted.file_id, payments = accepted.payments, "sent to the correspondent");
                return Ok(accepted.file_id);
            }
            Err(e @ CorrespondentError::Refused(_)) => return Err(e),
            Err(e @ CorrespondentError::Unavailable(_)) if attempt >= UPLOAD_ATTEMPTS => {
                return Err(e);
            }
            Err(e) => {
                tracing::warn!(file = %file_name, attempt, "upload failed: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// Ask about every batch still waiting, and record the results that are in. Returns how
/// many instructions it recorded.
pub async fn poll(s: &Settlement, c: &CorrespondentClient) -> Result<usize, String> {
    let words = |e: BrokerError| e.to_string();
    let overview = s.client.overview().await.map_err(words)?;
    let submitted = s.client.submitted().await.map_err(words)?;
    let mut recorded = 0;
    for batch in &overview.batches {
        let Some(file_id) = batch.correspondent_file_id.as_deref() else {
            continue;
        };
        if batch.status != BatchStatus::Written {
            continue;
        }
        let waiting: HashSet<i64> = submitted
            .iter()
            .filter(|i| i.batch_id == Some(batch.id))
            .map(|i| i.id)
            .collect();
        if waiting.is_empty() {
            continue;
        }
        let results = c.results(file_id).await.map_err(|e| e.to_string())?;
        if results.status != FileStatus::Done {
            continue;
        }
        for r in results.payments {
            if !waiting.contains(&r.instruction_id) {
                continue;
            }
            let status = if r.completed {
                InstructionStatus::Completed
            } else {
                InstructionStatus::Failed
            };
            match s
                .client
                .record_result(
                    r.instruction_id,
                    status,
                    r.reason.as_deref(),
                    r.conversion.clone(),
                )
                .await
            {
                Ok(_) => {}
                // Recorded meanwhile (another Settlement app polling the same Broker).
                Err(BrokerError::Rejected(msg)) => {
                    tracing::info!(instruction_id = r.instruction_id, "not recorded: {msg}");
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            }
            tracing::info!(instruction_id = r.instruction_id, %status, reason = r.reason.as_deref().unwrap_or(""), "correspondent result recorded");
            recorded += 1;
        }
    }
    Ok(recorded)
}

/// Poll forever, every `every`. The calls name no one: the Broker logs the results as
/// the Settlement app's own.
pub async fn run(s: Arc<Settlement>, every: Duration) {
    let Some(c) = s.correspondent.clone() else {
        return;
    };
    let mut ticks = tokio::time::interval(every);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The nostro check's differences last time, to log only when they change.
    let mut last = None;
    loop {
        ticks.tick().await;
        // One request ID per round: its calls to the correspondent and the Broker, and
        // the audit rows they make, can be found together.
        let id = common::request_id::generate();
        let span = tracing::info_span!("round", request_id = %id);
        let round = async {
            if let Err(e) = poll(&s, &c).await {
                tracing::warn!("couldn't collect the correspondent's results: {e}");
                return;
            }
            match crate::reconcile::run_check(&s, &c).await {
                Ok(r) => crate::reconcile::report(&r, &mut last),
                Err(e) => tracing::warn!("couldn't check the nostro accounts: {e}"),
            }
        };
        common::request_id::scope(id.into(), tracing::Instrument::instrument(round, span)).await;
    }
}
