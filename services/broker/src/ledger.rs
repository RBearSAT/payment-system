//! The ledger: what each of the Bank's own accounts (ACC-) holds, as a double-entry
//! journal (`ledger_entries`, `ledger_lines`; see the migration `…_ledger.sql`).
//!
//! | Method | Path                                  | What                                      |
//! |--------|---------------------------------------|-------------------------------------------|
//! | POST   | `/v1/bank-accounts/{id}/deposits`     | Cash paid into a deposit (admins)         |
//! | POST   | `/v1/bank-accounts/{id}/charges`      | A purchase on a card (admins)             |
//! | GET    | `/v1/bank-accounts/{id}/ledger`       | Its statement: lines newest first, with the balance after each |
//!
//! **When money moves**
//!
//! | What                                   | Posted                                          |
//! |----------------------------------------|-------------------------------------------------|
//! | a book payment (ACC → ACC, or someone at this Bank) | on its payment date: the debtor down, the creditor (or the deposit paid into) up |
//! | a payment out (ACH, checks, abroad)    | when it completes: the deposit down, the rail's clearing account up |
//! | an ACH pull into a deposit             | when it completes: the deposit up, ACH clearing down |
//! | cancelled or failed                    | nothing                                         |
//!
//! **Spending.** A deposit may spend what's *available*: its balance less its holds (the
//! payments out of it being sent: submitted), plus its product's overdraft limit. The money is checked when a payment is
//! sent, not when it's made (see `sending.rs`): one that's more than what's available
//! then fails. Holds can't outgrow the balance, since every debit is checked against
//! what's available. A card owes while its balance is negative: a charge may take it to
//! its credit limit, and a payment can't pay more than is owed.
//!
//! **Interest and fees.** Each closed day's interest, and the monthly fee, are posted on
//! the month's last day against `GL:interest-expense` and `GL:fee-income`
//! (`deposit_days`).
//!
//! **Opening deposits.** Money posted to a deposit pending funding makes it active once
//! its balance reaches its product's minimum (`products::activate_if_funded`).
//!
//! Each check and its posting share a transaction, with the account locked (an advisory
//! lock per account, taken in order), so two at once can't both spend the same money.

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    middleware,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use common::{
    accounts::{Account, AccountFamily, AccountKind, AccountStatus},
    instructions::{Instruction, Rail},
    ledger::{CardCharge, CashDeposit, MAX_POSTING_MINOR, StatementLine},
    money::format_amount,
};
use serde::Deserialize;
use sqlx::PgConnection;

use crate::{
    AppState, accounts, audit,
    auth::{self, Actor},
    error::AppError,
};

/// The Bank's own books (the other side of every customer posting).
pub const GL_CASH: &str = "GL:cash";
pub const GL_CARD_PURCHASES: &str = "GL:card-purchases";
/// The currencies bought for payments abroad: dollars in, the currency out.
pub const GL_FX_CONVERSION: &str = "GL:fx-conversion";
/// What payments abroad were quoted at, less what their currency cost: positive, a gain.
pub const GL_FX_GAIN_LOSS: &str = "GL:fx-gain-loss";
/// The Bank's fees (the flat fee on payments abroad), as they're earned.
pub const GL_FEE_INCOME: &str = "GL:fee-income";
/// The interest the Bank pays on deposits (`deposit_days`).
pub const GL_INTEREST_EXPENSE: &str = "GL:interest-expense";

/// Money on its way out or in through `rail`.
pub fn clearing(rail: Rail) -> String {
    format!("GL:clearing:{}", rail.as_str())
}

const USD: &str = "USD";
/// The most a payment abroad's currency may be said to cost: $10,000,000,000.00.
pub const MAX_CONVERSION_MINOR: i64 = 1_000_000_000_000;
const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/bank-accounts/{id}/deposits", post(cash_deposit))
        .route("/v1/bank-accounts/{id}/charges", post(card_charge))
        .route("/v1/bank-accounts/{id}/ledger", get(statement))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

/// Lock `refs` (ACC- accounts) for this transaction, in order, so concurrent spending
/// from one of them waits its turn.
pub async fn lock(conn: &mut PgConnection, refs: &[&str]) -> Result<(), AppError> {
    let mut refs: Vec<&str> = refs
        .iter()
        .copied()
        .filter(|r| r.starts_with("ACC-"))
        .collect();
    refs.sort_unstable();
    refs.dedup();
    for r in refs {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 7))")
            .bind(r)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// What `account` may spend: its balance less its holds, plus its product's overdraft
/// (read together, in one go).
pub async fn available(conn: &mut PgConnection, account: &str) -> Result<i64, AppError> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT ledger_posted($1) - ledger_held($1) + COALESCE((
             SELECT v.overdraft_limit_minor FROM bank_accounts a
             JOIN deposit_product_versions v ON v.id = a.product_version_id
             WHERE a.account_ref = $1), 0)",
    )
    .bind(account)
    .fetch_one(&mut *conn)
    .await?)
}

/// What's posted to `account` (negative on a card that owes).
pub async fn posted(conn: &mut PgConnection, account: &str) -> Result<i64, AppError> {
    Ok(sqlx::query_scalar::<_, i64>("SELECT ledger_posted($1)")
        .bind(account)
        .fetch_one(&mut *conn)
        .await?)
}

/// 400 if paying `amount` to card `card` would pay more than is owed on it.
pub async fn require_owed(
    conn: &mut PgConnection,
    card: &str,
    amount: i64,
) -> Result<(), AppError> {
    let owed = -posted(conn, card).await?;
    if amount > owed {
        return Err(AppError::BadRequest(format!(
            "that's more than is owed on {card}: {} USD",
            format_amount(owed.max(0), USD)
        )));
    }
    Ok(())
}

/// Add an entry with `lines` (account, amount), which must sum to zero.
pub async fn post_entry(
    conn: &mut PgConnection,
    kind: &str,
    instruction_id: Option<i64>,
    actor: &str,
    memo: &str,
    currency: &str,
    lines: &[(&str, i64)],
) -> Result<i64, AppError> {
    let lines: Vec<(&str, &str, i64)> = lines.iter().map(|(a, m)| (*a, currency, *m)).collect();
    post_lines(conn, kind, instruction_id, actor, memo, &lines).await
}

/// Add an entry with `lines` (account, currency, amount) in one or more currencies: each
/// currency's lines must sum to zero.
pub async fn post_lines(
    conn: &mut PgConnection,
    kind: &str,
    instruction_id: Option<i64>,
    actor: &str,
    memo: &str,
    lines: &[(&str, &str, i64)],
) -> Result<i64, AppError> {
    post_lines_at(conn, None, kind, instruction_id, actor, memo, lines).await
}

/// [`post_lines`], dated `at` rather than now: a closed day's interest and fees are dated
/// at the end of that day (`deposit_days`).
pub async fn post_lines_at(
    conn: &mut PgConnection,
    at: Option<DateTime<Utc>>,
    kind: &str,
    instruction_id: Option<i64>,
    actor: &str,
    memo: &str,
    lines: &[(&str, &str, i64)],
) -> Result<i64, AppError> {
    let mut sums: std::collections::BTreeMap<&str, i64> = Default::default();
    for (_, currency, amount) in lines {
        *sums.entry(currency).or_default() += amount;
    }
    if sums.values().any(|s| *s != 0) {
        return Err(AppError::Internal(format!(
            "a ledger entry ({kind}) doesn't balance"
        )));
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO ledger_entries (kind, instruction_id, actor, memo, at)
         VALUES ($1, $2, $3, $4, COALESCE($5, now())) RETURNING id",
    )
    .bind(kind)
    .bind(instruction_id)
    .bind(actor)
    .bind(memo)
    .bind(at)
    .fetch_one(&mut *conn)
    .await?;
    for (account, currency, amount) in lines.iter().filter(|(_, _, a)| *a != 0) {
        sqlx::query(
            "INSERT INTO ledger_lines (entry_id, account, currency, amount_minor)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(account)
        .bind(currency)
        .bind(amount)
        .execute(&mut *conn)
        .await?;
    }
    // A new deposit waiting for its opening deposit: this may be it.
    for (account, _, amount) in lines {
        if account.starts_with("ACC-") && *amount > 0 {
            crate::products::activate_if_funded(conn, account).await?;
            // A certificate of deposit's term begins with its opening deposit.
            crate::certificates::start_if_funded(conn, account).await?;
        }
    }
    Ok(id)
}

/// What an instruction costs its debtor here, in USD cents: what a payment abroad costs
/// in dollars with its fee, else its amount.
pub fn cost(i: &Instruction) -> i64 {
    i.fx.as_ref()
        .map_or(i.amount_minor, |f| f.source_amount_minor + f.fee_minor)
}

/// A book payment, posted as it's made: `debtor` down, `credited` (the creditor, or the
/// deposit a payee at this Bank is paid into) up.
pub async fn post_book(
    conn: &mut PgConnection,
    i: &Instruction,
    credited: &str,
    actor: &str,
) -> Result<(), AppError> {
    post_entry(
        conn,
        "book",
        Some(i.id),
        actor,
        &format!("instruction {}", i.id),
        USD,
        &[
            (&i.debtor_account, -i.amount_minor),
            (credited, i.amount_minor),
        ],
    )
    .await?;
    Ok(())
}

/// A filed instruction that completed: the Bank's own side of it moves, against the
/// rail's clearing account.
pub async fn post_settled(
    conn: &mut PgConnection,
    i: &Instruction,
    actor: &str,
) -> Result<(), AppError> {
    if i.rail.via_correspondent() {
        return post_abroad(conn, i, actor).await;
    }
    let clearing = clearing(i.rail);
    let mut lines: Vec<(&str, i64)> = Vec::new();
    // Out of a deposit: what it cost in dollars.
    if i.debtor_account.starts_with("ACC-") {
        lines.push((&i.debtor_account, -cost(i)));
        lines.push((&clearing, cost(i)));
    }
    // Into a deposit (an ACH pull): what arrived, in dollars.
    if i.creditor_account.starts_with("ACC-") {
        lines.push((&i.creditor_account, i.amount_minor));
        lines.push((&clearing, -i.amount_minor));
    }
    if lines.is_empty() {
        return Ok(());
    }
    // Two lines on one clearing account net to one.
    post_entry(
        conn,
        "settled",
        Some(i.id),
        actor,
        &format!("instruction {}", i.id),
        USD,
        &lines,
    )
    .await?;
    Ok(())
}

/// The nostro account (the Bank's money at the correspondent) in `currency`.
pub fn nostro(currency: &str) -> String {
    format!("GL:nostro:{}", currency.to_ascii_lowercase())
}

/// A payment abroad that completed, booked at what its currency cost (the correspondent's
/// rate, `i.settled`): the deposit pays what the customer was quoted, the currency bought
/// goes through `GL:fx-conversion` and out of the nostro, and the difference between the
/// quote and the cost is the Bank's exchange gain (positive) or loss. The fee is earned
/// then too.
///
/// | Currency | Lines |
/// |---|---|
/// | USD | deposit −(quoted + fee) · GL:fx-conversion +cost · GL:fx-gain-loss +(quoted − cost) · GL:fee-income +fee |
/// | the payment's | GL:fx-conversion −amount · GL:nostro:<currency> +amount |
async fn post_abroad(
    conn: &mut PgConnection,
    i: &Instruction,
    actor: &str,
) -> Result<(), AppError> {
    let settled = i.settled.as_ref().ok_or_else(|| {
        AppError::Internal(format!(
            "instruction {} completed abroad without what its currency cost",
            i.id
        ))
    })?;
    let fee = i.fx.as_ref().map_or(0, |f| f.fee_minor);
    let quoted = cost(i) - fee;
    let nostro = nostro(&i.currency);
    let mut lines: Vec<(&str, &str, i64)> = vec![
        (&i.debtor_account, USD, -(quoted + fee)),
        (GL_FX_CONVERSION, USD, settled.usd_minor),
        (GL_FX_GAIN_LOSS, USD, quoted - settled.usd_minor),
        (GL_FEE_INCOME, USD, fee),
    ];
    if i.currency == USD {
        // Dollars sent abroad: nothing to convert.
        lines = vec![
            (&i.debtor_account, USD, -(quoted + fee)),
            (&nostro, USD, quoted),
            (GL_FEE_INCOME, USD, fee),
        ];
    } else {
        lines.push((GL_FX_CONVERSION, &i.currency, -i.amount_minor));
        lines.push((&nostro, &i.currency, i.amount_minor));
    }
    post_lines(
        conn,
        "settled",
        Some(i.id),
        actor,
        &format!("instruction {} at {}", i.id, settled.rate),
        &lines,
    )
    .await?;
    Ok(())
}

// ---- POST /v1/bank-accounts/{id}/deposits and /charges ----

/// One of the Bank's accounts, locked, if it's of `kind` and open.
async fn bank_account(
    conn: &mut PgConnection,
    id: i64,
    kind: AccountKind,
) -> Result<Account, AppError> {
    let account = accounts::load(conn, AccountFamily::Bank, id, &auth::Scope::All).await?;
    if account.kind != kind {
        return Err(AppError::BadRequest(format!(
            "{} is a {}, not a {}",
            account.account_ref,
            account.kind.label(),
            kind.label()
        )));
    }
    // A deposit waiting for its opening deposit takes one in cash too, and a dormant
    // one takes money in (it doesn't wake it: only its owner reactivating it does).
    let open = account.status == AccountStatus::Active
        || (kind == AccountKind::Deposit
            && matches!(
                account.status,
                AccountStatus::PendingFunding | AccountStatus::Dormant
            ));
    if !open {
        return Err(AppError::Conflict(format!(
            "{} is {}: nothing can be posted to it",
            account.account_ref, account.status
        )));
    }
    lock(conn, &[&account.account_ref]).await?;
    Ok(account)
}

fn check_amount(amount_minor: i64) -> Result<(), AppError> {
    if !(1..=MAX_POSTING_MINOR).contains(&amount_minor) {
        return Err(AppError::BadRequest(format!(
            "the amount must be between 0.01 and {} USD",
            format_amount(MAX_POSTING_MINOR, USD)
        )));
    }
    Ok(())
}

fn clean_text(text: &str, what: &str) -> Result<String, AppError> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 100 || text.chars().any(char::is_control) {
        return Err(AppError::BadRequest(format!(
            "the {what} must be at most 100 characters"
        )));
    }
    Ok(text)
}

fn body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, AppError> {
    payload
        .map(|Json(v)| v)
        .map_err(|e| AppError::BadRequest(e.body_text()))
}

/// Cash paid into a deposit at the Bank.
async fn cash_deposit(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<CashDeposit>, JsonRejection>,
) -> Result<Json<Account>, AppError> {
    actor.require_admin("record cash deposits")?;
    let d = body(payload)?;
    check_amount(d.amount_minor)?;
    let memo = clean_text(&d.memo, "memo")?;
    let mut tx = s.db.begin().await?;
    let account = bank_account(&mut tx, id, AccountKind::Deposit).await?;
    let r = account.account_ref.as_str();
    // A certificate of deposit takes only its opening deposit.
    crate::certificates::refuse_money_in(&mut tx, r).await?;
    post_entry(
        &mut tx,
        "cash_deposit",
        None,
        actor.user()?,
        &memo,
        USD,
        &[(r, d.amount_minor), (GL_CASH, -d.amount_minor)],
    )
    .await?;
    audit::record(
        &mut tx,
        &actor,
        "ledger.cash_deposit",
        &format!("account {r}"),
        &format!(
            "{} USD paid in{}",
            format_amount(d.amount_minor, USD),
            if memo.is_empty() {
                String::new()
            } else {
                format!(": {memo}")
            }
        ),
    )
    .await?;
    let account = accounts::load(&mut tx, AccountFamily::Bank, id, &auth::Scope::All).await?;
    tx.commit().await?;
    tracing::info!(account = %account.account_ref, amount_minor = d.amount_minor, "cash deposit");
    Ok(Json(account))
}

/// A purchase on one of the Bank's cards, up to its credit limit.
async fn card_charge(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<CardCharge>, JsonRejection>,
) -> Result<Json<Account>, AppError> {
    actor.require_admin("post card charges")?;
    let c = body(payload)?;
    check_amount(c.amount_minor)?;
    let merchant = clean_text(&c.merchant, "merchant")?;
    if merchant.is_empty() {
        return Err(AppError::BadRequest("name the merchant".into()));
    }
    let mut tx = s.db.begin().await?;
    let card = bank_account(&mut tx, id, AccountKind::CreditCard).await?;
    let r = card.account_ref.as_str();
    let limit = card.details.credit_limit_minor.unwrap_or(0);
    let owed = -posted(&mut tx, r).await?;
    if owed + c.amount_minor > limit {
        return Err(AppError::BadRequest(format!(
            "over the credit limit: {r} has {} USD of its {} USD limit left",
            format_amount((limit - owed).max(0), USD),
            format_amount(limit, USD)
        )));
    }
    post_entry(
        &mut tx,
        "card_charge",
        None,
        actor.user()?,
        &merchant,
        USD,
        &[(r, -c.amount_minor), (GL_CARD_PURCHASES, c.amount_minor)],
    )
    .await?;
    audit::record(
        &mut tx,
        &actor,
        "ledger.card_charge",
        &format!("account {r}"),
        &format!("{} USD at {merchant}", format_amount(c.amount_minor, USD)),
    )
    .await?;
    let card = accounts::load(&mut tx, AccountFamily::Bank, id, &auth::Scope::All).await?;
    tx.commit().await?;
    tracing::info!(account = %card.account_ref, amount_minor = c.amount_minor, "card charge");
    Ok(Json(card))
}

// ---- GET /v1/bank-accounts/{id}/ledger ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatementParams {
    limit: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct StatementRow {
    entry_id: i64,
    at: chrono::DateTime<chrono::Utc>,
    kind: String,
    instruction_id: Option<i64>,
    memo: String,
    currency: String,
    amount_minor: i64,
    balance_after_minor: i64,
}

/// The account's statement, newest first: the owner's, or anyone's for an admin.
async fn statement(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    params: Result<Query<StatementParams>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Vec<StatementLine>>, AppError> {
    let scope = actor.scope()?;
    let Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let mut conn = s.db.acquire().await?;
    let account = accounts::load(&mut conn, AccountFamily::Bank, id, &scope).await?;
    let rows = sqlx::query_as::<_, StatementRow>(
        "SELECT * FROM (
             SELECT l.entry_id, e.at, e.kind, e.instruction_id, e.memo, l.currency,
                    l.amount_minor,
                    sum(l.amount_minor) OVER (ORDER BY l.id)::bigint AS balance_after_minor,
                    l.id
             FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id
             WHERE l.account = $1
         ) lines
         ORDER BY id DESC
         LIMIT $2",
    )
    .bind(&account.account_ref)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| StatementLine {
                entry_id: r.entry_id,
                at: r.at,
                kind: r.kind,
                instruction_id: r.instruction_id,
                memo: r.memo,
                currency: r.currency,
                amount_minor: r.amount_minor,
                balance_after_minor: r.balance_after_minor,
            })
            .collect(),
    ))
}
