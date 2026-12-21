//! Transaction endpoints. Each kind of instruction has its own collection, `{type}` being
//! `payments`, `transfers`, `disbursements` or `bill-payments`; and `instructions` holds
//! payments and transfers together, working out which a new one is (a transfer when both
//! sides belong to one person, a payment otherwise):
//!
//! | Method | Path                              | What                                          |
//! |--------|-----------------------------------|-----------------------------------------------|
//! | POST   | `/v1/{type}`                      | Create one (starts `pending`, dated: see `common::dates`) |
//! | GET    | `/v1/{type}`                      | List that type, newest first; `?status=&limit=` |
//! | GET    | `/v1/{type}/{id}`                 | Fetch one (404 if it's another type)          |
//! | POST   | `/v1/{type}/{id}/cancel`          | Cancel a pending one, before its window opens |
//! | POST   | `/v1/{type}/{id}/change`          | Change its amount or date, before its window opens |
//! | GET    | `/v1/transactions`                | Every type, newest first; `?kind=&status=&limit=` |
//! | GET    | `/v1/transactions/{id}`           | Fetch one, whatever its type                  |
//! | POST   | `/v1/transactions/{id}/result`    | Record the bank's answer: completed / failed  |
//!
//! Who may (see `auth.rs`): the web apps create, list and cancel; the Settlement app
//! lists, and records the bank's result. Nobody else. Unknown query parameters are
//! refused (400), so `/v1/payments?kind=transfer` can't quietly mean something else.
//!
//! Every instruction records who submitted it (`submitted_by`, from their identity
//! token). A user sees the ones they submitted and the ones that touch their own
//! accounts (anyone else's is 404), uses only their own accounts, and cancels or changes
//! only what they submitted (and changes it only while both its accounts are still
//! theirs); an admin sees, cancels and changes any. The Settlement app sees them all. An
//! account isn't given to someone else while another person has a payment pending on it
//! (`accounts::change_owner`).
//!
//! **Cancel and change** only until the instruction's window opens (`sends_on`, see
//! `common::dates`): after that it's being sent (409). A change keeps its number: the
//! amount, the payment date, or both, are updated in place, its binding made again, and
//! the old and new values are in the audit log (`instruction.change`, and the
//! database's own `database.change`). Nothing else about it can change.
//!
//! A payment to someone at this Bank (their EXT- payee entry, with this Bank's routing
//! number) is booked on its date into their deposit account (see `account_checks.rs`). The
//! payee stays the creditor; the deposit is kept in `book_account`, shown as `paid_into`
//! only to its owner and admins, so the payer never learns its reference.
//!
//! There's deliberately no DELETE: financial records are cancelled, never removed.
//!
//! **Idempotency.** `POST /v1/{type}` needs an `Idempotency-Key` header (16-64 letters,
//! digits, `-` or `_`; a UUID fits), kept with the instruction. The same key again, from
//! the same person, with the same request, answers 200 with the instruction already made
//! and `Idempotent-Replayed: true`, and makes nothing new; with a different request it's
//! refused (409). Two at once with one key: the database's unique index lets one in, and
//! the other gets its answer.
//!
//! The accounts are checked when an instruction is created, which also decides its rail
//! (see `account_checks.rs`), and again when the Settlement app writes its file
//! (`settlement.rs`). Only the Settlement app makes an instruction `submitted`, and only
//! it records the bank's result after that.

use axum::{
    Extension, Json, Router,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use common::instructions::{
    Collection, IDEMPOTENCY_HEADER, Instruction, InstructionChange, InstructionKind,
    InstructionStatus, MAX_REASON_LEN, NewInstruction, NewTransaction, REPLAYED_HEADER,
    StatusChange, valid_idempotency_key,
};
use serde::Deserialize;
use sqlx::PgConnection;

use crate::{
    AppState,
    account_checks::{self, Parties},
    audit,
    auth::{self, Actor, Caller, Scope},
    error::AppError,
    settlement,
};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

pub fn routes(state: AppState) -> Router<AppState> {
    // One set of handlers serves every collection: each one's routes carry it as an
    // extension, so `/v1/payments/…` can only ever see or change payments.
    let mut router = Router::new();
    for collection in Collection::ALL {
        let base = format!("/v1/{}", collection.path());
        router = router
            .route(
                &base,
                get(list_kind).post(create).layer(Extension(collection)),
            )
            .route(
                &format!("{base}/{{id}}"),
                get(fetch_kind).layer(Extension(collection)),
            )
            .route(
                &format!("{base}/{{id}}/cancel"),
                post(cancel).layer(Extension(collection)),
            )
            .route(
                &format!("{base}/{{id}}/change"),
                post(change).layer(Extension(collection)),
            );
    }
    router
        .route("/v1/transactions", get(list_all))
        .route("/v1/transactions/{id}", get(fetch_any))
        .route("/v1/transactions/{id}/result", post(record_result))
        .route_layer(middleware::from_fn_with_state(state, auth::any_caller))
}

/// A row as stored: kind, status and rail are TEXT, parsed into enums by
/// `into_instruction`.
#[derive(sqlx::FromRow)]
pub struct Row {
    id: i64,
    kind: String,
    status: String,
    amount_minor: i64,
    currency: String,
    debtor_account: String,
    creditor_account: String,
    reference: String,
    rail: String,
    batch_id: Option<i64>,
    source_amount_minor: Option<i64>,
    source_currency: Option<String>,
    fx_fee_minor: Option<i64>,
    fx_rate: Option<rust_decimal::Decimal>,
    fx_mid_rate: Option<rust_decimal::Decimal>,
    fx_margin_bps: Option<i32>,
    fx_quote_id: Option<String>,
    fx_rate_source: Option<String>,
    fx_quoted_at: Option<DateTime<Utc>>,
    failure_reason: Option<String>,
    settled_rate: Option<rust_decimal::Decimal>,
    settled_usd_minor: Option<i64>,
    submitted_by: String,
    payment_date: chrono::NaiveDate,
    sends_on: chrono::NaiveDate,
    rate_fixed_at: Option<DateTime<Utc>>,
    /// The deposit a payment to someone at this Bank went into (never shown as is).
    #[allow(dead_code)]
    book_account: Option<String>,
    /// `book_account`, when the person asking may see it (see [`paid_into`]); absent from
    /// queries that don't ask.
    #[sqlx(default)]
    paid_into: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

/// SQL: the instruction (in `payment_instructions`) may be seen by the person bound as
/// `$n`, NULL meaning everyone: they submitted it, or it touches one of their accounts.
pub fn visible_to(n: u8) -> String {
    format!(
        "(${n}::text IS NULL OR submitted_by = ${n} OR EXISTS (
             SELECT 1 FROM account_directory d
             WHERE d.owner = ${n}
               AND d.account_ref IN (debtor_account, creditor_account, book_account)))"
    )
}

/// SQL column `paid_into`: `book_account`, for the person bound as `$n` (NULL meaning
/// an admin or the Settlement app) when it's theirs; NULL otherwise.
fn paid_into(n: u8) -> String {
    format!(
        "CASE WHEN ${n}::text IS NULL OR EXISTS (
             SELECT 1 FROM bank_accounts b WHERE b.account_ref = book_account AND b.owner = ${n})
         THEN book_account END AS paid_into"
    )
}

impl Row {
    pub fn id(&self) -> i64 {
        self.id
    }

    pub fn into_instruction(self) -> Result<Instruction, AppError> {
        // The table keeps these all set or all empty.
        let fx = match (
            self.source_amount_minor,
            self.source_currency,
            self.fx_rate,
            self.fx_mid_rate,
            self.fx_margin_bps,
            self.fx_quote_id,
            self.fx_rate_source,
            self.fx_quoted_at,
        ) {
            (
                Some(source_amount_minor),
                Some(source_currency),
                Some(rate),
                Some(mid),
                Some(margin),
                Some(quote_id),
                Some(rate_source),
                Some(quoted_at),
            ) => Some(common::fx::FxDetails {
                source_amount_minor,
                source_currency,
                fee_minor: self.fx_fee_minor.unwrap_or(0),
                rate: rate.normalize().to_string(),
                mid_rate: mid.normalize().to_string(),
                margin_bps: u32::try_from(margin).map_err(|_| {
                    AppError::Internal(format!("instruction {}: margin {margin}", self.id))
                })?,
                quote_id,
                rate_source,
                quoted_at,
            }),
            _ => None,
        };
        Ok(Instruction {
            id: self.id,
            kind: self.kind.parse().map_err(AppError::Internal)?,
            status: self.status.parse().map_err(AppError::Internal)?,
            amount_minor: self.amount_minor,
            currency: self.currency,
            debtor_account: self.debtor_account,
            creditor_account: self.creditor_account,
            reference: self.reference,
            rail: self.rail.parse().map_err(AppError::Internal)?,
            batch_id: self.batch_id,
            payment_date: self.payment_date,
            sends_on: self.sends_on,
            fx,
            rate_fixed: self.rate_fixed_at.is_some(),
            failure_reason: self.failure_reason,
            settled: match (self.settled_rate, self.settled_usd_minor) {
                (Some(rate), Some(usd_minor)) => Some(common::correspondent::Conversion {
                    rate: rate.normalize().to_string(),
                    usd_minor,
                }),
                _ => None,
            },
            submitted_by: self.submitted_by,
            paid_into: self.paid_into,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

/// Use the same JSON error format for malformed bodies and query strings as for
/// everything else (axum's default is a plain-text response).
fn body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, AppError> {
    payload
        .map(|Json(v)| v)
        .map_err(|e| AppError::BadRequest(e.body_text()))
}

/// The unique index that keeps one instruction per idempotency key per person.
const IDEMPOTENCY_INDEX: &str = "payment_instructions_idempotency";

async fn create(
    State(s): State<AppState>,
    Extension(collection): Extension<Collection>,
    Extension(caller): Extension<Caller>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    payload: Result<Json<NewTransaction>, JsonRejection>,
) -> Result<Response, AppError> {
    caller.require(Caller::App, "create instructions")?;
    // Money the Bank pays out (refunds, payroll): admins only.
    if collection.kinds() == [InstructionKind::Disbursement] {
        actor.require_admin("make disbursements")?;
    }
    let submitted_by = actor.user()?.to_string();
    let scope = actor.scope()?;
    let key = idempotency_key(&headers)?;
    let new = body(payload)?
        .of_kind(collection.kinds()[0])
        .normalized()
        .map_err(AppError::BadRequest)?;
    // Asked before: the same answer, nothing new.
    if let Some(earlier) = replay(&s, collection, &submitted_by, &scope, &key, &new).await? {
        return Ok(earlier);
    }
    match insert(&s, collection, &actor, &submitted_by, &key, new.clone()).await {
        Ok(instruction) => Ok((StatusCode::CREATED, Json(instruction)).into_response()),
        // The same key at the same moment: the other request made it first.
        Err(AppError::Database(sqlx::Error::Database(db)))
            if db.constraint() == Some(IDEMPOTENCY_INDEX) =>
        {
            replay(&s, collection, &submitted_by, &scope, &key, &new)
                .await?
                .ok_or_else(|| {
                    AppError::Internal("an idempotency key was taken, then not found".into())
                })
        }
        Err(e) => Err(e),
    }
}

/// The request's `Idempotency-Key`, which it must have.
fn idempotency_key(headers: &HeaderMap) -> Result<String, AppError> {
    let Some(value) = headers.get(IDEMPOTENCY_HEADER) else {
        return Err(AppError::BadRequest(
            "an Idempotency-Key header is required: a new random key (a UUID) for each \
             instruction, and the same one again for a retry, so it can't be made twice"
                .into(),
        ));
    };
    match value.to_str().map(str::trim) {
        Ok(key) if valid_idempotency_key(key) => Ok(key.to_string()),
        _ => Err(AppError::BadRequest(
            "the Idempotency-Key must be 16 to 64 letters, digits, - or _ (a UUID fits)".into(),
        )),
    }
}

/// The instruction `key` already made for this person, as the answer to send again; or
/// `None` if it's a new key. The same key for a different request is a conflict.
async fn replay(
    s: &AppState,
    collection: Collection,
    submitted_by: &str,
    scope: &Scope,
    key: &str,
    new: &NewInstruction,
) -> Result<Option<Response>, AppError> {
    let row = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT *, {} FROM payment_instructions WHERE submitted_by = $1 AND idempotency_key = $2",
        paid_into(3)
    )))
    .bind(submitted_by)
    .bind(key)
    .bind(scope.owner())
    .fetch_optional(&s.db)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let earlier = row.into_instruction()?;
    let same = collection.kinds().contains(&earlier.kind)
        && earlier.amount_minor == new.amount_minor
        && earlier.currency == new.currency
        && earlier.debtor_account == new.debtor_account
        && earlier.creditor_account == new.creditor_account
        && earlier.reference == new.reference
        // Without a date it was made for the earliest one, which moves on with the days:
        // a retry that names none is the same request.
        && new
            .payment_date
            .is_none_or(|date| date == earlier.payment_date)
        && earlier.fx.as_ref().map(|f| f.quote_id.as_str()) == new.fx_quote_id.as_deref();
    if !same {
        return Err(AppError::Conflict(format!(
            "this Idempotency-Key was already used for a different instruction (#{}): send a \
             new key for a new instruction",
            earlier.id
        )));
    }
    tracing::info!(
        id = earlier.id,
        "the same request again: the instruction already made"
    );
    let mut response = Json(earlier).into_response();
    response
        .headers_mut()
        .insert(REPLAYED_HEADER, HeaderValue::from_static("true"));
    Ok(Some(response))
}

/// Check the accounts and make the instruction, in one transaction.
async fn insert(
    s: &AppState,
    collection: Collection,
    actor: &Actor,
    submitted_by: &str,
    key: &str,
    new: NewInstruction,
) -> Result<Instruction, AppError> {
    // Check the accounts and insert in one transaction, so the accounts can't change in between.
    let mut tx = s.db.begin().await?;
    let instruction = insert_in(&mut tx, s, collection, actor, submitted_by, key, new).await?;
    tx.commit().await?;
    tracing::info!(
        id = instruction.id,
        kind = %instruction.kind,
        rail = %instruction.rail,
        "instruction created"
    );
    Ok(instruction)
}

/// Check and insert a new instruction in the caller's transaction (which also opens a
/// deposit with it: `accounts::fund_opening`).
pub async fn insert_in(
    tx: &mut PgConnection,
    s: &AppState,
    collection: Collection,
    actor: &Actor,
    submitted_by: &str,
    key: &str,
    mut new: NewInstruction,
) -> Result<Instruction, AppError> {
    let scope = actor.scope()?;
    let accounts =
        account_checks::load(&mut *tx, &[&new.debtor_account, &new.creditor_account]).await?;
    // `/v1/instructions`: a transfer if the money stays with one person, else a payment.
    if collection == Collection::Instructions {
        new.kind =
            account_checks::derived_kind(&accounts, &new.debtor_account, &new.creditor_account);
    }
    let parties = Parties {
        kind: new.kind,
        currency: &new.currency,
        amount_minor: new.amount_minor,
        debtor: &new.debtor_account,
        creditor: &new.creditor_account,
        only_owner: scope.owner(),
    };
    let rail = account_checks::evaluate(&parties, &accounts).map_err(AppError::BadRequest)?;
    // Its date: a weekday, no earlier than its rail allows (see common::dates).
    let today = common::dates::today();
    let check = common::dates::by_check(rail);
    let payment_date = new
        .payment_date
        .unwrap_or_else(|| common::dates::earliest(check, today));
    if let Some(why) = common::dates::refuse(check, payment_date, today) {
        return Err(AppError::BadRequest(why));
    }
    let sends_on = common::dates::window_opens(rail, payment_date);
    // Someone at this Bank: the deposit it's booked into.
    let book_account = (rail == common::instructions::Rail::Book)
        .then(|| account_checks::book_account(&accounts, &new.creditor_account))
        .flatten();
    // A payment abroad takes its quote: the estimate it's made with (the rate is fixed
    // when it's sent); nothing else has one.
    let fx = match (&new.fx_quote_id, crate::fx::is_foreign(rail)) {
        (Some(id), true) => {
            Some(crate::fx::take(&mut *tx, &s.fx, id, actor.user()?, &new, rail).await?)
        }
        (None, true) => {
            return Err(AppError::BadRequest(format!(
                "a payment abroad ({}) needs a quote: get one from /v1/fx/quotes and send its fx_quote_id",
                rail.label()
            )));
        }
        (Some(_), false) => {
            return Err(AppError::BadRequest(
                "only payments abroad take a quote (fx_quote_id)".into(),
            ));
        }
        (None, false) => None,
    };
    // The money isn't checked now: it's checked when the payment is sent (claimed for a
    // file, or a book transfer posted on its date). Lock the Bank's accounts this touches
    // (in order) so a deposit being closed (see `accounts::require_empty_to_close`)
    // can't miss it.
    let credited = book_account
        .clone()
        .unwrap_or_else(|| new.creditor_account.clone());
    crate::ledger::lock(&mut *tx, &[&new.debtor_account, &credited]).await?;
    // Looked at again under the lock: a deposit may have been closed since.
    let closed: Option<String> = sqlx::query_scalar(
        "SELECT account_ref FROM bank_accounts
         WHERE account_ref = ANY($1) AND status = 'closed' LIMIT 1",
    )
    .bind([new.debtor_account.as_str(), credited.as_str()].as_slice())
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(r) = closed {
        return Err(AppError::Conflict(format!("{r} was just closed")));
    }
    // A savings product may limit the payments out a month (counted by payment date).
    if let Some(why) = crate::products::over_withdrawal_limit(
        &mut *tx,
        &new.debtor_account,
        payment_date,
        None,
        crate::products::PLANNED,
        0,
    )
    .await?
    {
        return Err(AppError::Conflict(why));
    }
    let status = InstructionStatus::Pending;
    let row = sqlx::query_as::<_, Row>(
        "INSERT INTO payment_instructions
             (kind, amount_minor, currency, debtor_account, creditor_account, reference, rail,
              status, source_amount_minor, source_currency, fx_rate, fx_mid_rate,
              fx_margin_bps, fx_quote_id, fx_rate_source, fx_quoted_at, submitted_by,
              book_account, idempotency_key, fx_fee_minor, payment_date, sends_on)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11::numeric, $12::numeric, $13, $14,
                 $15, $16, $17, $18, $19, $20, $21, $22)
         RETURNING *",
    )
    .bind(new.kind.as_str())
    .bind(new.amount_minor)
    .bind(&new.currency)
    .bind(&new.debtor_account)
    .bind(&new.creditor_account)
    .bind(&new.reference)
    .bind(rail.as_str())
    .bind(status.as_str())
    .bind(fx.as_ref().map(|f| f.source_amount_minor))
    .bind(fx.as_ref().map(|f| f.source_currency.as_str()))
    .bind(fx.as_ref().map(|f| f.rate.as_str()))
    .bind(fx.as_ref().map(|f| f.mid_rate.as_str()))
    .bind(fx.as_ref().map(|f| f.margin_bps as i32))
    .bind(fx.as_ref().map(|f| f.quote_id.as_str()))
    .bind(fx.as_ref().map(|f| f.rate_source.as_str()))
    .bind(fx.as_ref().map(|f| f.quoted_at))
    .bind(submitted_by)
    .bind(&book_account)
    .bind(key)
    .bind(fx.as_ref().map(|f| f.fee_minor))
    .bind(payment_date)
    .bind(sends_on)
    .fetch_one(&mut *tx)
    .await?;
    let instruction = row.into_instruction()?;
    crate::bindings::bind_instructions(&mut *tx, &s.keys.binder, &[instruction.id]).await?;
    audit::record(
        &mut *tx,
        actor,
        "instruction.create",
        &format!("instruction {}", instruction.id),
        &format!(
            "{} of {} {} from {} to {}, on {}{}",
            instruction.kind,
            common::money::format_amount(instruction.amount_minor, &instruction.currency),
            instruction.currency,
            instruction.debtor_account,
            instruction.creditor_account,
            instruction.payment_date,
            match (&instruction.fx, rail.is_filed()) {
                (Some(f), _) => format!(
                    ", for about {} {} at {} plus a fee of {} {} (quote {}; the rate is fixed \
                     when it's sent)",
                    common::money::format_amount(f.source_amount_minor, &f.source_currency),
                    f.source_currency,
                    f.rate,
                    common::money::format_amount(f.fee_minor, &f.source_currency),
                    f.source_currency,
                    f.quote_id
                ),
                (None, true) => String::new(),
                (None, false) => ", booked on that day".into(),
            }
        ),
    )
    .await?;
    Ok(instruction)
}

/// `GET /v1/transactions`: every type, optionally one.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    kind: Option<InstructionKind>,
    status: Option<InstructionStatus>,
    limit: Option<i64>,
}

/// `GET /v1/{type}`: the path is the kind, so there's no `kind` parameter.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KindListParams {
    status: Option<InstructionStatus>,
    limit: Option<i64>,
}

async fn list_kind(
    State(s): State<AppState>,
    Extension(collection): Extension<Collection>,
    Extension(actor): Extension<Actor>,
    params: Result<Query<KindListParams>, QueryRejection>,
) -> Result<Json<Vec<Instruction>>, AppError> {
    let scope = actor.scope()?;
    let Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    list(&s, &scope, Some(collection.kinds()), p.status, p.limit).await
}

async fn list_all(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Vec<Instruction>>, AppError> {
    let scope = actor.scope()?;
    let Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let kind = p.kind.map(|k| Collection::Of(k).kinds());
    list(&s, &scope, kind, p.status, p.limit).await
}

/// The kinds as the database stores them, for `kind = ANY($n)` (NULL: any kind).
fn kind_names(kinds: Option<&[InstructionKind]>) -> Option<Vec<&'static str>> {
    kinds.map(|ks| ks.iter().map(|k| k.as_str()).collect())
}

async fn list(
    s: &AppState,
    scope: &Scope,
    kinds: Option<&[InstructionKind]>,
    status: Option<InstructionStatus>,
    limit: Option<i64>,
) -> Result<Json<Vec<Instruction>>, AppError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    // NULL filter = "any", so one query covers every combination.
    let rows = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT *, {} FROM payment_instructions
         WHERE ($1::text[] IS NULL OR kind = ANY($1))
           AND ($2::text IS NULL OR status = $2)
           AND {}
         ORDER BY id DESC
         LIMIT $3",
        paid_into(4),
        visible_to(4)
    )))
    .bind(kind_names(kinds))
    .bind(status.map(InstructionStatus::as_str))
    .bind(limit)
    .bind(scope.owner())
    .fetch_all(&s.db)
    .await?;
    let instructions = rows
        .into_iter()
        .map(Row::into_instruction)
        .collect::<Result<_, _>>()?;
    Ok(Json(instructions))
}

async fn fetch_kind(
    State(s): State<AppState>,
    Extension(collection): Extension<Collection>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<Instruction>, AppError> {
    fetch(&s, &actor.scope()?, id, Some(collection.kinds())).await
}

async fn fetch_any(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<Instruction>, AppError> {
    fetch(&s, &actor.scope()?, id, None).await
}

/// One instruction (of one of `kinds`, when given), if `scope` may see it; 404 otherwise.
async fn fetch(
    s: &AppState,
    scope: &Scope,
    id: i64,
    kinds: Option<&[InstructionKind]>,
) -> Result<Json<Instruction>, AppError> {
    let row = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT *, {} FROM payment_instructions
         WHERE id = $1 AND ($2::text[] IS NULL OR kind = ANY($2)) AND {}",
        paid_into(3),
        visible_to(3)
    )))
    .bind(id)
    .bind(kind_names(kinds))
    .bind(scope.owner())
    .fetch_one(&s.db)
    .await?;
    Ok(Json(row.into_instruction()?))
}

/// `POST /v1/{type}/{id}/cancel`: a web app cancels a pending instruction of that type.
async fn cancel(
    State(s): State<AppState>,
    Extension(collection): Extension<Collection>,
    Extension(caller): Extension<Caller>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<Instruction>, AppError> {
    caller.require(Caller::App, "cancel instructions")?;
    // A user cancels only what they submitted; one they can merely see (it touches their
    // account) is 403, and one they can't see is 404.
    let scope = actor.scope()?;
    let Json(seen) = fetch(&s, &scope, id, Some(collection.kinds())).await?;
    if let Scope::Own(me) = &scope
        && seen.submitted_by != **me
    {
        return Err(AppError::Forbidden(
            "only whoever submitted an instruction, or an admin, may cancel it".into(),
        ));
    }
    change_status(
        &s,
        &actor,
        id,
        Some(collection),
        InstructionStatus::Cancelled,
        None,
        None,
    )
    .await
}

/// `POST /v1/transactions/{id}/result`: the bank's answer (completed / failed) for a
/// submitted instruction. It arrives where the file went: the Settlement app.
async fn record_result(
    State(s): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<StatusChange>, JsonRejection>,
) -> Result<Json<Instruction>, AppError> {
    caller.require(Caller::Settlement, "record a bank result")?;
    let change = body(payload)?;
    let next = change.status;
    let reason = change
        .reason
        .map(|r| r.trim().chars().take(MAX_REASON_LEN).collect::<String>())
        .filter(|r| !r.is_empty());
    if reason.is_some() && next != InstructionStatus::Failed {
        return Err(AppError::BadRequest(
            "only a failed result has a reason".into(),
        ));
    }
    if !matches!(
        next,
        InstructionStatus::Completed | InstructionStatus::Failed
    ) {
        return Err(AppError::BadRequest(
            "a bank result is completed or failed; instructions are cancelled at their own path, and become submitted when the Settlement app sends their file"
                .into(),
        ));
    }
    // Who may record it: payments abroad are answered by the correspondent bank, and only
    // the Settlement app's own poller (which names no one) records what it said. Every
    // other result is typed in by a person, who must be an admin: the Broker checks that
    // itself rather than trusting the Settlement app's own admin gate.
    let rail: Option<String> =
        sqlx::query_scalar("SELECT rail FROM payment_instructions WHERE id = $1")
            .bind(id)
            .fetch_optional(&s.db)
            .await?;
    let rail: common::instructions::Rail = rail
        .ok_or(AppError::NotFound)?
        .parse()
        .map_err(AppError::Internal)?;
    match (actor.is_named(), rail.via_correspondent()) {
        (true, true) => {
            return Err(AppError::Conflict(format!(
                "{} results come from the correspondent bank: the Settlement app records them by itself",
                rail.label()
            )));
        }
        (false, false) => {
            return Err(AppError::Forbidden(format!(
                "a {} result is recorded by an admin, signed in to the Settlement app",
                rail.label()
            )));
        }
        (true, false) if !actor.is_admin() => {
            return Err(AppError::Forbidden(
                "only admins record a bank result".into(),
            ));
        }
        _ => {}
    }
    // A payment abroad that completed says what its currency cost (the correspondent's
    // rate): it's booked at that. Nothing else has one.
    let conversion = match (change.conversion, next, rail.via_correspondent()) {
        (Some(c), InstructionStatus::Completed, true) => {
            let rate = common::fx::parse_rate(&c.rate)
                .map_err(|e| AppError::BadRequest(format!("conversion rate: {e}")))?;
            if !(1..=crate::ledger::MAX_CONVERSION_MINOR).contains(&c.usd_minor) {
                return Err(AppError::BadRequest(
                    "the conversion's usd_minor must be a positive amount".into(),
                ));
            }
            Some((rate, c.usd_minor))
        }
        (None, InstructionStatus::Completed, true) => {
            return Err(AppError::BadRequest(format!(
                "a completed {} payment needs its conversion: the rate the correspondent charged, and what that cost in dollars",
                rail.label()
            )));
        }
        (Some(_), _, _) => {
            return Err(AppError::BadRequest(
                "only a completed payment abroad has a conversion".into(),
            ));
        }
        (None, _, _) => None,
    };
    // The Settlement app records the correspondent's results by itself, for no one in
    // particular: they're logged as its own.
    let actor = if actor.is_named() {
        actor
    } else {
        Actor::service(caller, "settlement-app")
    };
    change_status(&s, &actor, id, None, next, reason.as_deref(), conversion).await
}

/// Move instruction `id` (in `collection`, when given: another kind is 404) to `next`.
/// `FOR UPDATE` locks the instruction, so two concurrent requests can't both change it.
/// Accounts aren't re-checked: the money has already moved (or not) by the time the bank
/// replies.
async fn change_status(
    s: &AppState,
    actor: &Actor,
    id: i64,
    collection: Option<Collection>,
    next: InstructionStatus,
    reason: Option<&str>,
    conversion: Option<(rust_decimal::Decimal, i64)>,
) -> Result<Json<Instruction>, AppError> {
    actor.user()?;
    let mut tx = s.db.begin().await?;
    let current = lock(&mut tx, id).await?;
    if collection.is_some_and(|c| !c.holds(current.kind)) {
        return Err(AppError::NotFound);
    }
    // A book transfer never goes in a file: before its date it can only be cancelled.
    if !current.rail.is_filed() && next != InstructionStatus::Cancelled {
        return Err(AppError::Conflict(format!(
            "instruction {id} is a book transfer: it's posted on its date, with no bank result"
        )));
    }
    if !current.status.can_become(next) {
        return Err(AppError::Conflict(refusal(id, current.status, next)));
    }
    if next == InstructionStatus::Cancelled && !current.changeable(common::dates::today()) {
        return Err(AppError::Conflict(being_sent(&current)));
    }
    // A bank result only makes sense once the file has actually reached the outbox.
    if let Some(batch_id) = current.batch_id
        && !settlement::batch_written(&mut tx, batch_id).await?
    {
        return Err(AppError::Conflict(format!(
            "instruction {id}'s transaction file hasn't been written yet"
        )));
    }

    let row = sqlx::query_as::<_, Row>(
        "UPDATE payment_instructions
         SET status = $1, failure_reason = $3, settled_rate = $4, settled_usd_minor = $5,
             updated_at = now()
         WHERE id = $2
         RETURNING *",
    )
    .bind(next.as_str())
    .bind(id)
    .bind(reason)
    .bind(conversion.map(|(r, _)| r))
    .bind(conversion.map(|(_, u)| u))
    .fetch_one(&mut *tx)
    .await?;
    let settled = match (&current.fx, conversion) {
        (Some(f), Some((rate, usd))) => format!(
            ", at the correspondent's rate {}: cost {} USD, quoted {} USD",
            rate.normalize(),
            common::money::format_amount(usd, "USD"),
            common::money::format_amount(f.source_amount_minor, "USD")
        ),
        _ => String::new(),
    };
    audit::record(
        &mut tx,
        actor,
        "instruction.status",
        &format!("instruction {id}"),
        &match reason {
            Some(r) => format!("{} → {next}: {r}", current.status),
            None => format!("{} → {next}{settled}", current.status),
        },
    )
    .await?;
    // Whoever's payment it is hears that it failed.
    if next == InstructionStatus::Failed {
        crate::notices::payment_failed(
            &mut tx,
            id,
            reason.unwrap_or("the bank reported that it failed"),
        )
        .await?;
    }
    // A payment that completed moves money: posted to the ledger with its result.
    let instruction = row.into_instruction()?;
    if next == InstructionStatus::Completed {
        crate::ledger::post_settled(&mut tx, &instruction, actor.user()?).await?;
    }
    tx.commit().await?;
    tracing::info!(id, status = %next, "instruction status changed");
    Ok(Json(instruction))
}

/// Why `i`, pending but in its window, can no longer be cancelled or changed.
fn being_sent(i: &Instruction) -> String {
    format!(
        "instruction {} is already being sent (from {}, for {}): it can't be cancelled or \
         changed now",
        i.id, i.sends_on, i.payment_date
    )
}

/// `POST /v1/{type}/{id}/change`: a new amount or payment date (or both) for a pending
/// instruction whose window hasn't opened, kept under its number. Whoever submitted it,
/// or an admin.
async fn change(
    State(s): State<AppState>,
    Extension(collection): Extension<Collection>,
    Extension(caller): Extension<Caller>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<InstructionChange>, JsonRejection>,
) -> Result<Json<Instruction>, AppError> {
    caller.require(Caller::App, "change instructions")?;
    let wanted = body(payload)?;
    if wanted.amount_minor.is_none() && wanted.payment_date.is_none() {
        return Err(AppError::BadRequest(
            "give a new amount_minor, a new payment_date, or both".into(),
        ));
    }
    let scope = actor.scope()?;
    let Json(seen) = fetch(&s, &scope, id, Some(collection.kinds())).await?;
    if let Scope::Own(me) = &scope
        && seen.submitted_by != **me
    {
        return Err(AppError::Forbidden(
            "only whoever submitted an instruction, or an admin, may change it".into(),
        ));
    }
    let mut tx = s.db.begin().await?;
    let before = lock(&mut tx, id).await?;
    // A user made it with two accounts of their own, and changes it only while they still
    // are: an account given to someone else since (an admin can't do that now, while it's
    // pending; see `accounts::change_owner`) isn't theirs to pay more from.
    if let Scope::Own(me) = &scope {
        let theirs: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT account_ref) FROM account_directory
             WHERE account_ref IN ($1, $2) AND owner = $3",
        )
        .bind(&before.debtor_account)
        .bind(&before.creditor_account)
        .bind(&**me)
        .fetch_one(&mut *tx)
        .await?;
        if theirs != 2 {
            tracing::warn!(
                id,
                "refused: a change by someone no longer owning its accounts"
            );
            return Err(AppError::Forbidden(format!(
                "instruction {id} uses an account that's no longer yours: it can be \
                 cancelled, but not changed"
            )));
        }
    }
    let today = common::dates::today();
    if before.status != InstructionStatus::Pending {
        return Err(AppError::Conflict(format!(
            "instruction {id} is {} and can't be changed",
            before.status
        )));
    }
    if !before.changeable(today) {
        return Err(AppError::Conflict(being_sent(&before)));
    }
    let amount = wanted.amount_minor.unwrap_or(before.amount_minor);
    if amount <= 0 {
        return Err(AppError::BadRequest(
            "the amount must be more than zero".into(),
        ));
    }
    if amount > before.rail.max_amount_minor() {
        return Err(AppError::BadRequest(format!(
            "{} payments can be at most {} {}",
            before.rail.label(),
            common::money::format_amount(before.rail.max_amount_minor(), &before.currency),
            before.currency
        )));
    }
    let check = common::dates::by_check(before.rail);
    let date = wanted.payment_date.unwrap_or(before.payment_date);
    if wanted.payment_date.is_some()
        && let Some(why) = common::dates::refuse(check, date, today)
    {
        return Err(AppError::BadRequest(why));
    }
    let sends_on = common::dates::window_opens(before.rail, date);
    // Abroad, the amount is what arrives: its dollar estimate moves with it, at the rate
    // it was made with (the rate itself is fixed when it's sent).
    let source = match (&before.fx, amount != before.amount_minor) {
        (Some(f), true) => {
            let rate: rust_decimal::Decimal = f
                .rate
                .parse()
                .map_err(|_| AppError::Internal(format!("instruction {id}: its rate")))?;
            let usd = common::fx::source_for(amount, &f.source_currency, &before.currency, rate)
                .map_err(AppError::BadRequest)?;
            s.fx.check_wire_limit(before.rail, usd)?;
            Some(usd)
        }
        (Some(f), false) => Some(f.source_amount_minor),
        (None, _) => None,
    };
    if amount == before.amount_minor && date == before.payment_date {
        return Err(AppError::BadRequest(
            "that's what it already is: nothing to change".into(),
        ));
    }
    if date != before.payment_date
        && let Some(why) = crate::products::over_withdrawal_limit(
            &mut tx,
            &before.debtor_account,
            date,
            Some(id),
            crate::products::PLANNED,
            0,
        )
        .await?
    {
        return Err(AppError::Conflict(why));
    }
    sqlx::query(
        "UPDATE payment_instructions
         SET amount_minor = $2, source_amount_minor = $3, payment_date = $4, sends_on = $5,
             updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(amount)
    .bind(source)
    .bind(date)
    .bind(sends_on)
    .execute(&mut *tx)
    .await?;
    if !crate::bindings::rebind_changed(&mut tx, &s.keys.binder, &before).await? {
        return Err(AppError::Conflict(format!(
            "instruction {id} isn't as the Broker wrote it (its binding doesn't check): an \
             admin must look into it"
        )));
    }
    let mut what = Vec::new();
    if amount != before.amount_minor {
        what.push(format!(
            "amount {} → {} {}",
            common::money::format_amount(before.amount_minor, &before.currency),
            common::money::format_amount(amount, &before.currency),
            before.currency
        ));
    }
    if date != before.payment_date {
        what.push(format!("payment date {} → {date}", before.payment_date));
    }
    audit::record(
        &mut tx,
        &actor,
        "instruction.change",
        &format!("instruction {id}"),
        &what.join("; "),
    )
    .await?;
    tx.commit().await?;
    tracing::info!(id, "instruction changed: {}", what.join("; "));
    // As the person sees it (`paid_into` only for whom it's theirs).
    fetch(&s, &scope, id, Some(collection.kinds())).await
}

async fn lock(conn: &mut PgConnection, id: i64) -> Result<Instruction, AppError> {
    sqlx::query_as::<_, Row>("SELECT * FROM payment_instructions WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_one(conn)
        .await?
        .into_instruction()
}

/// Why `current` can't become `next`, in words.
fn refusal(id: i64, current: InstructionStatus, next: InstructionStatus) -> String {
    use InstructionStatus::*;
    match (current, next) {
        (c, _) if c.is_final() => format!("instruction {id} is already {c} and can't change"),
        (Pending, Completed | Failed) => format!(
            "instruction {id} is still pending: it can be {next} once its file has been sent to the bank"
        ),
        (Submitted, Cancelled) => {
            format!("instruction {id} has been sent to the bank and can't be cancelled")
        }
        _ => format!("instruction {id} is {current} and can't become {next}"),
    }
}
