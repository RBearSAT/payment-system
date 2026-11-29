//! Finishing batches left claimed: by a crash between writing a file and telling the
//! Broker, or by an upload whose fate the correspondent couldn't confirm.
//!
//! Every `RECOVER_SECONDS` (60), each batch claimed for more than
//! `RECOVER_STALE_MINUTES` (10: far longer than writing and sending a file takes) is
//! settled from what's actually true:
//!
//! | Its file in the outbox | Abroad: the correspondent           | Then         |
//! |------------------------|-------------------------------------|--------------|
//! | there                  | has it (`GET /files?name=`)         | **written**, with its id |
//! | there                  | says it never got it                | **released**, the file taken out |
//! | there                  | can't be asked                      | left claimed: asked again next minute |
//! | there (ACH, checks)    | —                                   | **written**  |
//! | not there              | —                                   | **released**: nothing was sent |
//!
//! A batch is never released while its file might have reached the correspondent: its
//! instructions would go back to pending and be paid again in a new file.
//!
//! It trusts this app's outbox to hold every file written, so it only finishes batches
//! claimed with this outbox's id (the Broker notes it on each claim, and refuses anyone
//! else's written or release). A second Settlement app with its own outbox leaves this
//! one's batches alone, so recovery can stay on in every copy; `RECOVER_STALE_MINUTES=0`
//! still turns it off. A batch claimed by an outbox that's gone for good stays claimed:
//! nothing can tell whether its file was sent.

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use common::{correspondent::CorrespondentClient, settlement::Batch};

use crate::pages::Settlement;

/// Claimed this long, a batch is finished, unless `RECOVER_STALE_MINUTES` says otherwise.
pub const DEFAULT_STALE_MINUTES: i64 = 10;

/// What to do with one stale batch.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Written {
        file_name: String,
        sha256: String,
        correspondent_file_id: Option<String>,
    },
    /// Release it; take its file out first if there is one.
    Release {
        reason: String,
        remove_file: Option<String>,
    },
    /// Leave it claimed for now.
    Wait(String),
}

/// Whether the correspondent has a file, as far as it could be asked.
pub enum Found {
    Yes(String),
    No,
    Unknown(String),
}

/// The rules (see the module docs), on what was found.
pub fn decide(file: Option<(String, String)>, abroad: Option<Found>) -> Action {
    let Some((file_name, sha256)) = file else {
        return Action::Release {
            reason: "left claimed, and its file was never written".into(),
            remove_file: None,
        };
    };
    match abroad {
        None => Action::Written {
            file_name,
            sha256,
            correspondent_file_id: None,
        },
        Some(Found::Yes(id)) => Action::Written {
            file_name,
            sha256,
            correspondent_file_id: Some(id),
        },
        Some(Found::No) => Action::Release {
            reason: "left claimed, and the correspondent never got its file".into(),
            remove_file: Some(file_name),
        },
        Some(Found::Unknown(e)) => Action::Wait(e),
    }
}

/// The batches due for recovery: this outbox's, claimed long enough.
pub fn stale<'a>(
    claimed: &'a [Batch],
    outbox: &str,
    now: DateTime<Utc>,
    after: TimeDelta,
) -> Vec<&'a Batch> {
    claimed
        .iter()
        .filter(|b| b.outbox.as_deref() == Some(outbox) && now - b.updated_at > after)
        .collect()
}

/// Settle every stale claimed batch. Returns how many were settled.
pub async fn once(s: &Settlement, after: TimeDelta) -> Result<usize, String> {
    let overview = s.client.overview().await.map_err(|e| e.to_string())?;
    let mut settled = 0;
    for batch in stale(&overview.claimed, s.client.outbox(), Utc::now(), after) {
        let file = s
            .outbox
            .find(batch.rail, batch.id)
            .map_err(|e| format!("batch {}: can't look in the outbox: {e}", batch.id))?;
        let abroad = if batch.rail.via_correspondent() {
            match (&file, &s.correspondent) {
                (Some((name, _)), Some(c)) => Some(ask(c, name).await),
                (Some(_), None) => Some(Found::Unknown(
                    "there's no correspondent to ask (CORRESPONDENT_TOKEN)".into(),
                )),
                (None, _) => None,
            }
        } else {
            None
        };
        match decide(file, abroad) {
            Action::Written {
                file_name,
                sha256,
                correspondent_file_id,
            } => {
                s.client
                    .written(
                        batch.id,
                        &file_name,
                        &sha256,
                        correspondent_file_id.as_deref(),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                tracing::warn!(batch_id = batch.id, file = %file_name, "recovered a batch left claimed: written");
                if correspondent_file_id.is_some() {
                    crate::outbox::taken(&s.outbox, batch.rail, &file_name);
                }
                settled += 1;
            }
            Action::Release {
                reason,
                remove_file,
            } => {
                if let Some(name) = remove_file
                    && let Err(e) = s.outbox.remove(batch.rail, &name)
                {
                    tracing::warn!(file = %name, "couldn't take the unsent file out of the outbox: {e}");
                }
                s.client
                    .release(batch.id, &reason)
                    .await
                    .map_err(|e| e.to_string())?;
                tracing::warn!(batch_id = batch.id, %reason, "recovered a batch left claimed: released");
                settled += 1;
            }
            Action::Wait(why) => {
                tracing::warn!(batch_id = batch.id, %why, "a batch is still claimed: its file may be at the correspondent");
            }
        }
    }
    Ok(settled)
}

async fn ask(c: &CorrespondentClient, name: &str) -> Found {
    match c.find(name).await {
        Ok(Some(a)) => Found::Yes(a.file_id),
        Ok(None) => Found::No,
        Err(e) => Found::Unknown(e.to_string()),
    }
}

/// Recover forever, every `every`, batches claimed for longer than `after`.
pub async fn run(s: Arc<Settlement>, every: std::time::Duration, after: TimeDelta) {
    let mut ticks = tokio::time::interval(every);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        // One request ID per round, as for the correspondent's (see correspondent::run).
        let id = common::request_id::generate();
        let span = tracing::info_span!("round", request_id = %id);
        let round = async {
            if let Err(e) = once(&s, after).await {
                tracing::warn!("couldn't recover batches left claimed: {e}");
            }
        };
        common::request_id::scope(id.into(), tracing::Instrument::instrument(round, span)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> Option<(String, String)> {
        Some(("sepa-000007-x.xml".into(), "ab".repeat(32)))
    }

    #[test]
    fn a_file_the_correspondent_has_is_written_with_its_id() {
        assert_eq!(
            decide(file(), Some(Found::Yes("F-1".into()))),
            Action::Written {
                file_name: "sepa-000007-x.xml".into(),
                sha256: "ab".repeat(32),
                correspondent_file_id: Some("F-1".into()),
            }
        );
    }

    #[test]
    fn never_released_while_the_correspondent_might_have_it() {
        assert!(matches!(
            decide(file(), Some(Found::Unknown("timed out".into()))),
            Action::Wait(_)
        ));
    }

    #[test]
    fn released_once_the_correspondent_says_no() {
        assert!(matches!(
            decide(file(), Some(Found::No)),
            Action::Release { remove_file: Some(n), .. } if n == "sepa-000007-x.xml"
        ));
    }

    #[test]
    fn a_file_at_home_is_written_and_no_file_is_released() {
        assert!(matches!(
            decide(file(), None),
            Action::Written {
                correspondent_file_id: None,
                ..
            }
        ));
        assert!(matches!(
            decide(None, None),
            Action::Release {
                remove_file: None,
                ..
            }
        ));
    }

    #[test]
    fn only_batches_claimed_long_enough_are_due() {
        use common::{instructions::Rail, settlement::BatchStatus};
        let now = Utc::now();
        let batch = |id, minutes, outbox: &str| Batch {
            id,
            rail: Rail::Sepa,
            status: BatchStatus::Claimed,
            instruction_count: 1,
            totals: vec![],
            file_name: None,
            file_sha256: None,
            error: None,
            correspondent_file_id: None,
            outbox: Some(outbox.into()),
            by_hand: false,
            created_at: now - chrono::TimeDelta::minutes(minutes),
            updated_at: now - chrono::TimeDelta::minutes(minutes),
        };
        let mine = "O-00000000000000aa";
        let claimed = [
            batch(1, 11, mine),
            batch(2, 1, mine),
            batch(3, 11, "O-00000000000000bb"),
        ];
        let due: Vec<i64> = stale(
            &claimed,
            mine,
            now,
            TimeDelta::minutes(DEFAULT_STALE_MINUTES),
        )
        .iter()
        .map(|b| b.id)
        .collect();
        assert_eq!(
            due,
            [1],
            "a batch claimed a minute ago may still be being written, and another outbox's isn't ours to judge"
        );
    }
}
