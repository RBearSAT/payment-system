//! Payments being sent: what happens when a payment enters its window (its `sends_on`;
//! see `common::dates`). Until then it can still change or be cancelled, and nothing is
//! checked against its money.
//!
//! - **In a file** (ACH, checks, Bacs, SEPA, wires): an admin has the Settlement app
//!   claim a batch (`settlement.rs`), which takes only payments whose window has opened.
//!   First each payment abroad gets its exchange rate from the correspondent, then
//!   ([`fix_rates`]); its fx details were the estimate it was made with. Then each one's
//!   money is checked ([`check_funds`]): its deposit must have what it costs (abroad, in
//!   dollars with the fee), counting what the batch takes before it. One that hasn't is
//!   **failed**, with the reason, and never sent.
//! - **Book transfers** are posted on their date ([`run_books`], every
//!   `BOOK_POST_SECONDS`, 60): their accounts checked again, the money there (and a card
//!   owing at least as much), then booked and completed; otherwise failed, with why.
//!
//! Everything here is recorded in the audit log as the Broker's own (`broker`).

use std::{collections::HashMap, time::Duration};

use chrono::NaiveDate;
use common::{
    accounts::AccountKind,
    instructions::{Instruction, InstructionStatus, Rail},
    money::format_amount,
};
use sqlx::PgConnection;

use crate::{
    AppState,
    account_checks::{self, Parties},
    audit,
    auth::{Actor, Caller},
    error::AppError,
    instructions::Row,
    ledger,
};

pub const DEFAULT_BOOK_SECONDS: u64 = 60;
/// At most this many in one round (the rest go in the next).
const MAX_PER_ROUND: i64 = 500;

fn broker() -> Actor {
    Actor::service(Caller::Settlement, "broker")
}

/// Fail pending instruction `id`, which can't be sent, keeping why.
async fn fail(conn: &mut PgConnection, id: i64, why: &str) -> Result<(), AppError> {
    let changed = sqlx::query(
        "UPDATE payment_instructions SET status = 'failed', failure_reason = $2, updated_at = now()
         WHERE id = $1 AND status = 'pending'",
    )
    .bind(id)
    .bind(why)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if changed == 1 {
        audit::record(
            conn,
            &broker(),
            "instruction.status",
            &format!("instruction {id}"),
            &format!(
                "{} → {}: {why}",
                InstructionStatus::Pending,
                InstructionStatus::Failed
            ),
        )
        .await?;
        crate::notices::payment_failed(conn, id, why).await?;
        tracing::info!(instruction_id = id, "failed as it was sent: {why}");
    }
    Ok(())
}

/// Why a deposit can't pay `needed` USD cents, having `have`.
fn short(account: &str, have: i64, needed: i64) -> String {
    format!(
        "not enough money when it was sent: {account} had {} USD available, and it needed {} USD",
        format_amount(have.max(0), "USD"),
        format_amount(needed, "USD")
    )
}

/// The payments abroad on `rail` whose window has opened by `today`: each gets its
/// exchange rate now. One the correspondent can't rate now stays pending (the claim says
/// why) and is tried again with the next claim.
pub async fn fix_rates(s: &AppState, rail: Rail, today: NaiveDate) -> Result<(), AppError> {
    if !crate::fx::is_foreign(rail) {
        return Ok(());
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT * FROM payment_instructions
         WHERE status = 'pending' AND rail = $1 AND sends_on <= $2 AND rate_fixed_at IS NULL
         ORDER BY id LIMIT $3",
    )
    .bind(rail.as_str())
    .bind(today)
    .bind(MAX_PER_ROUND)
    .fetch_all(&s.db)
    .await?;
    for row in rows {
        let before = row.into_instruction()?;
        // Asked outside any transaction: nothing waits on the correspondent.
        let fx = match crate::fx::fix_rate(s, &before).await {
            Ok(fx) => fx,
            Err(e) => {
                tracing::warn!(
                    instruction_id = before.id,
                    "its rate can't be fixed yet: {e}"
                );
                continue;
            }
        };
        let mut tx = s.db.begin().await?;
        let changed = sqlx::query(
            "UPDATE payment_instructions
             SET source_amount_minor = $2, fx_rate = $3::numeric, fx_mid_rate = $4::numeric,
                 fx_margin_bps = $5, fx_quote_id = $6, fx_rate_source = $7, fx_quoted_at = $8,
                 rate_fixed_at = now(), updated_at = now()
             WHERE id = $1 AND status = 'pending' AND rate_fixed_at IS NULL",
        )
        .bind(before.id)
        .bind(fx.source_amount_minor)
        .bind(&fx.rate)
        .bind(&fx.mid_rate)
        .bind(fx.margin_bps as i32)
        .bind(&fx.quote_id)
        .bind(&fx.rate_source)
        .bind(fx.quoted_at)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed != 1 {
            continue; // cancelled or fixed meanwhile
        }
        crate::bindings::rebind_changed(&mut tx, &s.keys.binder, &before).await?;
        let estimate = before
            .fx
            .as_ref()
            .map(|f| f.source_amount_minor)
            .unwrap_or(0);
        audit::record(
            &mut tx,
            &broker(),
            "instruction.rate",
            &format!("instruction {}", before.id),
            &format!(
                "rate fixed as it's sent: {} (quote {}), {} {} for {} {} (estimated {} {})",
                fx.rate,
                fx.quote_id,
                format_amount(fx.source_amount_minor, &fx.source_currency),
                fx.source_currency,
                format_amount(before.amount_minor, &before.currency),
                before.currency,
                format_amount(estimate, &fx.source_currency),
                fx.source_currency,
            ),
        )
        .await?;
        tx.commit().await?;
    }
    Ok(())
}

/// Of `due` (being claimed, locked), those whose money is there, in order: each deposit
/// pays what it costs from what's available, less what the ones before it in this batch
/// take. The rest are failed. Locks the deposits (in order) for the rest of `conn`'s
/// transaction.
pub async fn check_funds(
    conn: &mut PgConnection,
    due: Vec<Instruction>,
) -> Result<Vec<Instruction>, AppError> {
    let mut debtors: Vec<&str> = due
        .iter()
        .map(|i| i.debtor_account.as_str())
        .filter(|r| r.starts_with("ACC-"))
        .collect();
    debtors.sort_unstable();
    debtors.dedup();
    let debtors: Vec<String> = debtors.into_iter().map(String::from).collect();
    let refs: Vec<&str> = debtors.iter().map(String::as_str).collect();
    ledger::lock(conn, &refs).await?;
    let mut left: HashMap<String, i64> = HashMap::new();
    for r in &debtors {
        left.insert(r.clone(), ledger::available(conn, r).await?);
    }
    // Payments out of each deposit this batch sends, by month (for withdrawal limits).
    let mut sending: HashMap<(String, NaiveDate), i64> = HashMap::new();
    let mut ok = Vec::with_capacity(due.len());
    for i in due {
        let Some(have) = left.get_mut(&i.debtor_account) else {
            ok.push(i); // an ACH pull: the money comes from the other bank
            continue;
        };
        let month = (i.debtor_account.clone(), first_of_month(i.payment_date));
        let before = sending.get(&month).copied().unwrap_or(0);
        if let Some(why) = crate::products::over_withdrawal_limit(
            conn,
            &i.debtor_account,
            i.payment_date,
            Some(i.id),
            crate::products::SENT,
            before,
        )
        .await?
        {
            fail(conn, i.id, &format!("not sent: {why}")).await?;
            continue;
        }
        let cost = ledger::cost(&i);
        if *have >= cost {
            *have -= cost;
            *sending.entry(month).or_default() += 1;
            ok.push(i);
        } else {
            let why = short(&i.debtor_account, *have, cost);
            fail(conn, i.id, &why).await?;
        }
    }
    Ok(ok)
}

/// The first day of `d`'s month.
fn first_of_month(d: NaiveDate) -> NaiveDate {
    use chrono::Datelike;
    d.with_day(1).unwrap_or(d)
}

/// Post every book transfer due by `today`. Returns how many were posted and failed.
pub async fn post_books(s: &AppState, today: NaiveDate) -> Result<(usize, usize), AppError> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM payment_instructions
         WHERE status = 'pending' AND rail = 'book' AND sends_on <= $1
         ORDER BY id LIMIT $2",
    )
    .bind(today)
    .bind(MAX_PER_ROUND)
    .fetch_all(&s.db)
    .await?;
    let (mut posted, mut failed) = (0, 0);
    for id in ids {
        let mut tx = s.db.begin().await?;
        let row: Option<Row> = sqlx::query_as(
            "SELECT * FROM payment_instructions WHERE id = $1 AND status = 'pending'
             FOR UPDATE SKIP LOCKED",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else { continue };
        let i = row.into_instruction()?;
        match book(&mut tx, &i).await? {
            Ok(credited) => {
                ledger::post_book(&mut tx, &i, &credited, &i.submitted_by).await?;
                sqlx::query(
                    "UPDATE payment_instructions SET status = 'completed', updated_at = now()
                     WHERE id = $1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                audit::record(
                    &mut tx,
                    &broker(),
                    "instruction.status",
                    &format!("instruction {id}"),
                    &format!(
                        "{} → {}: booked on its date, {}",
                        InstructionStatus::Pending,
                        InstructionStatus::Completed,
                        i.payment_date
                    ),
                )
                .await?;
                posted += 1;
            }
            Err(why) => {
                fail(&mut tx, id, &why).await?;
                failed += 1;
            }
        }
        tx.commit().await?;
    }
    if posted + failed > 0 {
        tracing::info!(posted, failed, "book transfers due today");
    }
    Ok((posted, failed))
}

/// Can book transfer `i` go now? The account it's booked into, or why not.
async fn book(
    conn: &mut PgConnection,
    i: &Instruction,
) -> Result<Result<String, String>, AppError> {
    let accounts = account_checks::load(conn, &[&i.debtor_account, &i.creditor_account]).await?;
    let parties = Parties {
        kind: i.kind,
        currency: &i.currency,
        amount_minor: i.amount_minor,
        debtor: &i.debtor_account,
        creditor: &i.creditor_account,
        only_owner: None,
    };
    match account_checks::evaluate(&parties, &accounts) {
        Ok(Rail::Book) => {}
        Ok(rail) => return Ok(Err(format!("its accounts now need the {rail} rail"))),
        Err(why) => return Ok(Err(why)),
    }
    let credited = account_checks::book_account(&accounts, &i.creditor_account)
        .unwrap_or_else(|| i.creditor_account.clone());
    ledger::lock(conn, &[&i.debtor_account, &credited]).await?;
    let have = ledger::available(conn, &i.debtor_account).await?;
    if have < i.amount_minor {
        return Ok(Err(short(&i.debtor_account, have, i.amount_minor)));
    }
    if let Some(why) = crate::products::over_withdrawal_limit(
        conn,
        &i.debtor_account,
        i.payment_date,
        Some(i.id),
        crate::products::SENT,
        0,
    )
    .await?
    {
        return Ok(Err(format!("not sent: {why}")));
    }
    if accounts
        .get(&i.creditor_account)
        .is_some_and(|c| c.kind == AccountKind::CreditCard)
        && let Err(e) = ledger::require_owed(conn, &i.creditor_account, i.amount_minor).await
    {
        return Ok(Err(e.to_string()));
    }
    Ok(Ok(credited))
}

/// Post the book transfers due, every `every`, forever.
pub async fn run_books(s: AppState, every: Duration) {
    let mut ticks = tokio::time::interval(every);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(e) = post_books(&s, common::dates::today()).await {
            tracing::warn!("couldn't post the book transfers due: {e}");
        }
    }
}
