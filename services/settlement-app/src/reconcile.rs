//! Nostro reconciliation: the correspondent's statement of the Bank's accounts there,
//! checked payment by payment against what the Broker's ledger moved through them.
//!
//! The statement starts when its account opened (`opened_at`); the ledger's movements
//! since then should be the statement's own, payment for payment and amount for amount.
//! A difference is only flagged (on the Settlement page, and in the log when it changes):
//! payments abroad keep going.
//!
//! A payment the correspondent paid whose result isn't recorded here yet (its instruction
//! still `submitted`) is waiting, not a difference: the next poll records it.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, Utc};
use common::{
    correspondent::{CorrespondentClient, NostroStatement},
    settlement::NostroLedger,
};

use crate::pages::Settlement;

/// One currency's check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrencyCheck {
    pub currency: String,
    /// Not on the correspondent's statement at all (`None`).
    pub opened_at: Option<DateTime<Utc>>,
    pub balance_minor: Option<i64>,
    /// What the statement moved since it opened (negative: money out).
    pub correspondent_moved_minor: i64,
    /// What the ledger moved since then.
    pub ledger_moved_minor: i64,
    /// Paid by the correspondent, result not recorded yet.
    pub waiting: usize,
    pub differences: Vec<Difference>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Difference {
    /// The correspondent paid it; the ledger has nothing (and it isn't waiting).
    OnlyAtCorrespondent {
        instruction_id: i64,
        amount_minor: i64,
    },
    /// The ledger booked it; the correspondent's statement doesn't have it.
    OnlyInLedger {
        instruction_id: i64,
        amount_minor: i64,
    },
    AmountsDiffer {
        instruction_id: i64,
        correspondent_minor: i64,
        ledger_minor: i64,
    },
}

impl Difference {
    /// In words, amounts in `currency`.
    pub fn describe(&self, currency: &str) -> String {
        let f = |m: i64| format!("{} {currency}", common::money::format_amount(m, currency));
        match self {
            Self::OnlyAtCorrespondent {
                instruction_id,
                amount_minor,
            } => format!(
                "#{instruction_id}: the correspondent moved {}, the ledger nothing",
                f(*amount_minor)
            ),
            Self::OnlyInLedger {
                instruction_id,
                amount_minor,
            } => format!(
                "#{instruction_id}: the ledger moved {}, the correspondent's statement nothing",
                f(*amount_minor)
            ),
            Self::AmountsDiffer {
                instruction_id,
                correspondent_minor,
                ledger_minor,
            } => format!(
                "#{instruction_id}: the correspondent moved {}, the ledger {}",
                f(*correspondent_minor),
                f(*ledger_minor)
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconciliation {
    pub currencies: Vec<CurrencyCheck>,
    /// The ledger's exchange gain (positive) or loss, USD cents, since it began.
    pub fx_gain_loss_minor: i64,
    /// The ledger had more lines than it sends: the check is incomplete.
    pub truncated: bool,
}

impl Reconciliation {
    pub fn differences(&self) -> usize {
        self.currencies.iter().map(|c| c.differences.len()).sum()
    }

    /// A short summary of the differences, to notice when they change.
    pub fn signature(&self) -> String {
        self.currencies
            .iter()
            .flat_map(|c| {
                c.differences
                    .iter()
                    .map(move |d| format!("{}:{}", c.currency, d.describe(&c.currency)))
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// Where to ask the ledger from: the earliest statement start (or the beginning).
pub fn since(statement: &NostroStatement) -> DateTime<Utc> {
    statement
        .accounts
        .iter()
        .map(|a| a.opened_at)
        .collect::<Option<Vec<_>>>()
        .and_then(|starts| starts.into_iter().min())
        .unwrap_or(DateTime::UNIX_EPOCH)
}

/// Check `statement` against `ledger`; `waiting` are the instructions still submitted.
pub fn compare(
    statement: &NostroStatement,
    ledger: &NostroLedger,
    waiting: &HashSet<i64>,
) -> Reconciliation {
    let mut currencies = Vec::new();
    let mut seen = BTreeSet::new();
    for account in &statement.accounts {
        seen.insert(account.currency.clone());
        let mut theirs: BTreeMap<i64, i64> = BTreeMap::new();
        for e in &account.entries {
            *theirs.entry(e.instruction_id).or_default() += e.amount_minor;
        }
        let ours = ledger_moves(ledger, &account.currency, account.opened_at);
        currencies.push(check(
            &account.currency,
            account.opened_at,
            Some(account.balance_minor),
            account.balance_minor - account.opening_minor,
            &theirs,
            &ours,
            waiting,
        ));
    }
    // Currencies the ledger moved that the correspondent doesn't hold at all.
    let others: BTreeSet<&str> = ledger
        .lines
        .iter()
        .map(|l| l.currency.as_str())
        .filter(|c| !seen.contains(*c))
        .collect();
    for currency in others {
        let ours = ledger_moves(ledger, currency, None);
        currencies.push(check(
            currency,
            None,
            None,
            0,
            &BTreeMap::new(),
            &ours,
            waiting,
        ));
    }
    Reconciliation {
        currencies,
        fx_gain_loss_minor: ledger.fx_gain_loss_minor,
        truncated: ledger.truncated,
    }
}

fn ledger_moves(
    ledger: &NostroLedger,
    currency: &str,
    since: Option<DateTime<Utc>>,
) -> BTreeMap<i64, i64> {
    let mut ours: BTreeMap<i64, i64> = BTreeMap::new();
    for l in ledger
        .lines
        .iter()
        .filter(|l| l.currency == currency && since.is_none_or(|s| l.at >= s))
    {
        *ours.entry(l.instruction_id).or_default() += l.amount_minor;
    }
    ours
}

fn check(
    currency: &str,
    opened_at: Option<DateTime<Utc>>,
    balance_minor: Option<i64>,
    correspondent_moved_minor: i64,
    theirs: &BTreeMap<i64, i64>,
    ours: &BTreeMap<i64, i64>,
    waiting: &HashSet<i64>,
) -> CurrencyCheck {
    let mut differences = Vec::new();
    let mut waiting_count = 0;
    let ids: BTreeSet<i64> = theirs.keys().chain(ours.keys()).copied().collect();
    for id in ids {
        match (theirs.get(&id), ours.get(&id)) {
            (Some(t), Some(o)) if t == o => {}
            (Some(t), Some(o)) => differences.push(Difference::AmountsDiffer {
                instruction_id: id,
                correspondent_minor: *t,
                ledger_minor: *o,
            }),
            (Some(_), None) if waiting.contains(&id) => waiting_count += 1,
            (Some(t), None) => differences.push(Difference::OnlyAtCorrespondent {
                instruction_id: id,
                amount_minor: *t,
            }),
            (None, Some(o)) => differences.push(Difference::OnlyInLedger {
                instruction_id: id,
                amount_minor: *o,
            }),
            (None, None) => {}
        }
    }
    CurrencyCheck {
        currency: currency.to_string(),
        opened_at,
        balance_minor,
        correspondent_moved_minor,
        ledger_moved_minor: ours.values().sum(),
        waiting: waiting_count,
        differences,
    }
}

/// Ask both sides and compare.
pub async fn run_check(s: &Settlement, c: &CorrespondentClient) -> Result<Reconciliation, String> {
    let statement = c.nostro().await.map_err(|e| e.to_string())?;
    let ledger = s
        .client
        .nostro(since(&statement))
        .await
        .map_err(|e| e.to_string())?;
    let waiting: HashSet<i64> = s
        .client
        .submitted()
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|i| i.id)
        .collect();
    Ok(compare(&statement, &ledger, &waiting))
}

/// Log the differences when they change (called after each poll).
pub fn report(r: &Reconciliation, last: &mut Option<String>) {
    let now = r.signature();
    if last.as_deref() == Some(now.as_str()) {
        return;
    }
    if now.is_empty() {
        if last.is_some() {
            tracing::info!("the nostro accounts match the correspondent's statement again");
        }
    } else {
        tracing::warn!(
            differences = r.differences(),
            "the nostro accounts don't match the correspondent's statement: {now}"
        );
    }
    *last = Some(now);
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::{
        correspondent::{NostroAccount, NostroEntry},
        settlement::NostroLine,
    };

    fn at(s: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + s, 0).unwrap()
    }

    fn entry(id: i64, amount: i64) -> NostroEntry {
        NostroEntry {
            at: at(10),
            instruction_id: id,
            amount_minor: amount,
            file_id: "F".into(),
            conversion: None,
        }
    }

    fn line(id: i64, currency: &str, amount: i64, t: i64) -> NostroLine {
        NostroLine {
            at: at(t),
            instruction_id: id,
            currency: currency.into(),
            amount_minor: amount,
        }
    }

    fn statement(entries: Vec<NostroEntry>) -> NostroStatement {
        let moved: i64 = entries.iter().map(|e| e.amount_minor).sum();
        NostroStatement {
            accounts: vec![NostroAccount {
                currency: "EUR".into(),
                opened_at: Some(at(0)),
                opening_minor: 1_000_000,
                balance_minor: 1_000_000 + moved,
                entries,
            }],
        }
    }

    fn ledger(lines: Vec<NostroLine>) -> NostroLedger {
        NostroLedger {
            lines,
            truncated: false,
            fx_gain_loss_minor: 42,
        }
    }

    #[test]
    fn matching_statement_is_clean() {
        let r = compare(
            &statement(vec![entry(1, -500), entry(2, -700)]),
            &ledger(vec![line(1, "EUR", -500, 20), line(2, "EUR", -700, 30)]),
            &HashSet::new(),
        );
        assert_eq!(r.differences(), 0, "{r:?}");
        let c = &r.currencies[0];
        assert_eq!(
            (c.correspondent_moved_minor, c.ledger_moved_minor),
            (-1_200, -1_200)
        );
        assert_eq!(r.signature(), "");
        assert_eq!(r.fx_gain_loss_minor, 42);
    }

    #[test]
    fn each_kind_of_difference() {
        let r = compare(
            &statement(vec![
                entry(1, -500),
                entry(2, -700),
                entry(3, -900),
                entry(4, -100),
            ]),
            &ledger(vec![
                line(1, "EUR", -500, 20),
                line(2, "EUR", -701, 20),
                line(5, "EUR", -300, 20),
                // Before the statement opened: not compared.
                line(6, "EUR", -800, -5),
                // A currency the correspondent doesn't hold.
                line(7, "CHF", -50, 20),
            ]),
            // #4 is paid, its result not recorded yet.
            &HashSet::from([4]),
        );
        let eur = &r.currencies[0];
        assert_eq!(eur.waiting, 1);
        assert_eq!(
            eur.differences,
            vec![
                Difference::AmountsDiffer {
                    instruction_id: 2,
                    correspondent_minor: -700,
                    ledger_minor: -701
                },
                Difference::OnlyAtCorrespondent {
                    instruction_id: 3,
                    amount_minor: -900
                },
                Difference::OnlyInLedger {
                    instruction_id: 5,
                    amount_minor: -300
                },
            ]
        );
        let chf = &r.currencies[1];
        assert_eq!((chf.currency.as_str(), chf.opened_at), ("CHF", None));
        assert_eq!(chf.differences.len(), 1);
        assert_eq!(r.differences(), 4);
        assert!(
            eur.differences[0]
                .describe("EUR")
                .contains("-7.00 EUR, the ledger -7.01 EUR")
        );
    }

    #[test]
    fn since_is_the_earliest_start() {
        let mut s = statement(vec![]);
        let mut gbp = s.accounts[0].clone();
        gbp.currency = "GBP".into();
        gbp.opened_at = Some(at(-60));
        s.accounts.push(gbp);
        assert_eq!(since(&s), at(-60));
        s.accounts[1].opened_at = None;
        assert_eq!(since(&s), DateTime::UNIX_EPOCH);
    }

    #[test]
    fn report_logs_only_changes() {
        let clean = compare(&statement(vec![]), &ledger(vec![]), &HashSet::new());
        let mut last = None;
        report(&clean, &mut last);
        assert_eq!(last.as_deref(), Some(""));
        let off = compare(
            &statement(vec![]),
            &ledger(vec![line(9, "EUR", -1, 5)]),
            &HashSet::new(),
        );
        report(&off, &mut last);
        assert!(last.as_deref().unwrap().contains("#9"));
    }
}
