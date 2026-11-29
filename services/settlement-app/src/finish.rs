//! Finishing, by hand, a batch claimed by another outbox: one that's gone for good, so
//! its recovery (`recover.rs`) never will. An admin does it from the batch page.
//!
//! | The batch                         | Abroad: the correspondent's files for it | May be         |
//! |-----------------------------------|------------------------------------------|----------------|
//! | not claimed, or claimed by this app's own outbox, or for under 10 minutes | — | nothing: this app's recovery, or nothing, finishes it |
//! | claimed by another outbox         | one                                      | **written**, with that file |
//! | claimed by another outbox         | none                                     | **released**   |
//! | claimed by another outbox         | several, or it can't be asked            | nothing yet    |
//! | claimed by another outbox (ACH, checks) | —                                  | either, once the admin confirms they checked whether the file was sent |
//!
//! A reason is required; the Broker records it in one audit row. What's allowed is
//! worked out again when the admin submits, the correspondent asked again.

use chrono::Utc;
use common::{
    correspondent::{FoundFile, batch_prefix},
    settlement::{Batch, BatchFinish, BatchStatus, FINISH_BY_HAND_AFTER_MINUTES, FinishAction},
};

use crate::pages::Settlement;

/// What may be done with a batch, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub claimed_by: String,
    pub release: bool,
    pub written: bool,
    /// ACH, checks: the admin must confirm they checked whether the file was sent.
    pub needs_confirm: bool,
    /// Abroad: the one file the correspondent has for it.
    pub found: Option<FoundFile>,
    /// What the page says about it.
    pub note: String,
}

/// What the correspondent said about a batch's files.
pub enum Asked {
    Files(Vec<FoundFile>),
    Unknown(String),
    NotAbroad,
}

/// `None` when the batch isn't one to finish by hand (see the module docs).
pub fn options(batch: &Batch, own_outbox: &str, asked: Asked) -> Option<Options> {
    let claimed_by = batch.outbox.as_deref()?;
    if batch.status != BatchStatus::Claimed || claimed_by == own_outbox {
        return None;
    }
    let minutes = (Utc::now() - batch.updated_at).num_minutes();
    let mut o = Options {
        claimed_by: claimed_by.to_string(),
        release: false,
        written: false,
        needs_confirm: false,
        found: None,
        note: String::new(),
    };
    if minutes < FINISH_BY_HAND_AFTER_MINUTES {
        o.note = format!(
            "Claimed by outbox {claimed_by} {minutes} minutes ago: it may still be at work. It \
             can be finished by hand once it's been claimed {FINISH_BY_HAND_AFTER_MINUTES} \
             minutes."
        );
        return Some(o);
    }
    match asked {
        Asked::NotAbroad => {
            o.release = true;
            o.written = true;
            o.needs_confirm = true;
            o.note = format!(
                "Claimed by outbox {claimed_by}, which isn't this app's: only it knew whether \
                 the file was written and sent. Check with whoever sends {} files to the bank: \
                 if it was sent, mark it written; if not, release it (its instructions go \
                 back to pending and are paid in a new file).",
                batch.rail.label()
            );
        }
        Asked::Unknown(why) => {
            o.note = format!(
                "Claimed by outbox {claimed_by}. The correspondent can't be asked whether it \
                 has the file ({why}), so it can't be finished yet."
            );
        }
        Asked::Files(files) => match files.as_slice() {
            [] => {
                o.release = true;
                o.note = format!(
                    "Claimed by outbox {claimed_by}. The correspondent never got a file for \
                     it, so it can be released: its instructions go back to pending."
                );
            }
            [one] => {
                o.written = true;
                o.found = Some(one.clone());
                o.note = format!(
                    "Claimed by outbox {claimed_by}. The correspondent has its file, {} (its \
                     id {}): mark it written, and its results are collected as usual.",
                    one.file_name, one.file_id
                );
            }
            many => {
                o.note = format!(
                    "Claimed by outbox {claimed_by}. The correspondent has {} files for it, so \
                     which was sent isn't clear: it can't be finished here.",
                    many.len()
                );
            }
        },
    }
    Some(o)
}

/// [`options`] for `batch`, asking the correspondent if it goes abroad.
pub async fn options_for(s: &Settlement, batch: &Batch) -> Option<Options> {
    let own = s.outbox.id().ok()?;
    let claimed_elsewhere =
        batch.status == BatchStatus::Claimed && batch.outbox.as_deref().is_some_and(|o| o != own);
    if !claimed_elsewhere {
        return None;
    }
    let asked = if !batch.rail.via_correspondent() {
        Asked::NotAbroad
    } else {
        match &s.correspondent {
            None => Asked::Unknown("this app has no correspondent set up".into()),
            Some(c) => match c.find_prefix(&batch_prefix(batch.rail, batch.id)).await {
                Ok(found) => Asked::Files(found.files),
                Err(e) => Asked::Unknown(e.to_string()),
            },
        }
    };
    options(batch, &own, asked)
}

/// What the admin asked for, checked against what's allowed now. The Broker's body.
pub fn request(
    o: &Options,
    action: FinishAction,
    reason: &str,
    confirmed: bool,
) -> Result<BatchFinish, String> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err("Say why it's being finished by hand.".into());
    }
    let allowed = match action {
        FinishAction::Release => o.release,
        FinishAction::Written => o.written,
    };
    if !allowed {
        return Err(format!(
            "It can't be {} now. {}",
            match action {
                FinishAction::Release => "released",
                FinishAction::Written => "marked written",
            },
            o.note
        ));
    }
    if o.needs_confirm && !confirmed {
        return Err("Confirm you checked whether the file was sent to the bank.".into());
    }
    Ok(BatchFinish {
        action,
        claimed_by: o.claimed_by.clone(),
        reason: reason.to_string(),
        file_name: (action == FinishAction::Written)
            .then(|| o.found.as_ref().map(|f| f.file_name.clone()))
            .flatten(),
        correspondent_file_id: (action == FinishAction::Written)
            .then(|| o.found.as_ref().map(|f| f.file_id.clone()))
            .flatten(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::instructions::Rail;

    fn batch(rail: Rail, minutes: i64, outbox: Option<&str>) -> Batch {
        let at = Utc::now() - chrono::TimeDelta::minutes(minutes);
        Batch {
            id: 7,
            rail,
            status: BatchStatus::Claimed,
            instruction_count: 1,
            totals: vec![],
            file_name: None,
            file_sha256: None,
            error: None,
            correspondent_file_id: None,
            outbox: outbox.map(String::from),
            by_hand: false,
            created_at: at,
            updated_at: at,
        }
    }

    const OWN: &str = "O-0000000000000001";
    const GONE: &str = "O-00000000000000ff";

    fn file(n: &str) -> FoundFile {
        FoundFile {
            file_name: n.into(),
            file_id: "F-1".into(),
        }
    }

    #[test]
    fn only_another_outbox_s_stale_batch() {
        assert_eq!(
            options(&batch(Rail::Ach, 60, Some(OWN)), OWN, Asked::NotAbroad),
            None
        );
        assert_eq!(
            options(&batch(Rail::Ach, 60, None), OWN, Asked::NotAbroad),
            None
        );
        let mut written = batch(Rail::Ach, 60, Some(GONE));
        written.status = BatchStatus::Written;
        assert_eq!(options(&written, OWN, Asked::NotAbroad), None);
        let fresh = options(&batch(Rail::Ach, 2, Some(GONE)), OWN, Asked::NotAbroad).unwrap();
        assert!(!fresh.release && !fresh.written && fresh.note.contains("may still be at work"));
    }

    #[test]
    fn at_home_either_once_confirmed() {
        let o = options(&batch(Rail::Ach, 60, Some(GONE)), OWN, Asked::NotAbroad).unwrap();
        assert!(o.release && o.written && o.needs_confirm);
        assert!(request(&o, FinishAction::Release, "lost pod", false).is_err());
        assert!(request(&o, FinishAction::Release, "  ", true).is_err());
        let r = request(&o, FinishAction::Written, "sent by hand", true).unwrap();
        assert_eq!((r.claimed_by.as_str(), r.file_name), (GONE, None));
    }

    #[test]
    fn abroad_follows_the_correspondent() {
        let b = batch(Rail::Sepa, 60, Some(GONE));
        let none = options(&b, OWN, Asked::Files(vec![])).unwrap();
        assert!(none.release && !none.written && !none.needs_confirm);
        assert!(request(&none, FinishAction::Written, "x", true).is_err());

        let one = options(&b, OWN, Asked::Files(vec![file("sepa-000007-x.xml")])).unwrap();
        assert!(!one.release && one.written);
        let r = request(&one, FinishAction::Written, "it arrived", false).unwrap();
        assert_eq!(r.file_name.as_deref(), Some("sepa-000007-x.xml"));
        assert_eq!(r.correspondent_file_id.as_deref(), Some("F-1"));
        assert!(
            request(&one, FinishAction::Release, "x", true).is_err(),
            "it has it"
        );

        let two = Asked::Files(vec![file("a"), file("b")]);
        let many = options(&b, OWN, two).unwrap();
        assert!(!many.release && !many.written && many.note.contains("2 files"));
        let down = options(&b, OWN, Asked::Unknown("timed out".into())).unwrap();
        assert!(!down.release && !down.written && down.note.contains("timed out"));
    }
}
