//! Sending files to the correspondent bank, and recording what it says happened.
//!
//! Bacs, SEPA and wire files are uploaded once they're in the outbox. The correspondent
//! checks the file and either takes it (its id is kept on the batch) or refuses it, and
//! then the batch is released: its instructions go back to pending, and the file is taken
//! out of the outbox, since it was never sent. An upload that can't get an answer is tried
//! again (the correspondent gives the same file the same id, so nothing is paid twice).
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

/// Upload a written file. `Ok(id)` once the correspondent has it, `Err(reason)` if it
/// refused it or couldn't be reached (the reason is safe to store: no numbers).
pub async fn send(
    c: &CorrespondentClient,
    rail: Rail,
    file_name: &str,
    contents: Zeroizing<String>,
) -> Result<String, String> {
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
            Err(CorrespondentError::Refused(reason)) => {
                return Err(format!("the correspondent refused the file: {reason}"));
            }
            Err(e @ CorrespondentError::Unavailable(_)) if attempt >= UPLOAD_ATTEMPTS => {
                return Err(e.to_string());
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
                .record_result(r.instruction_id, status, r.reason.as_deref())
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
    loop {
        ticks.tick().await;
        if let Err(e) = poll(&s, &c).await {
            tracing::warn!("couldn't collect the correspondent's results: {e}");
        }
    }
}
