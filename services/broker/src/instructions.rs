//! Payment-instruction endpoints:
//!
//! | Method | Path                 | What                                             |
//! |--------|----------------------|--------------------------------------------------|
//! | POST   | `/instructions`      | Create one (starts `pending`)                    |
//! | GET    | `/instructions`      | List, newest first; `?kind=&status=&limit=`      |
//! | GET    | `/instructions/{id}` | Fetch one                                        |
//! | PATCH  | `/instructions/{id}` | Cancel a pending one; complete / fail a submitted one |
//!
//! Who may (see `auth.rs`): the web apps create, list and cancel; the Settlement app
//! lists, and records the bank's result (completed / failed). Nobody else.
//!
//! There's deliberately no DELETE: financial records are cancelled, never removed.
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
    http::StatusCode,
    middleware,
    routing::get,
};
use chrono::{DateTime, Utc};
use common::instructions::{
    Instruction, InstructionKind, InstructionStatus, NewInstruction, StatusChange,
};
use serde::Deserialize;
use sqlx::PgConnection;

use crate::{
    AppState,
    account_checks::{self, Parties},
    audit,
    auth::Actor,
    auth::{self, Caller},
    error::AppError,
    settlement,
};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/instructions", get(list).post(create))
        .route("/instructions/{id}", get(fetch).patch(change_status))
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
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl Row {
    pub fn into_instruction(self) -> Result<Instruction, AppError> {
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

async fn create(
    State(s): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<NewInstruction>, JsonRejection>,
) -> Result<(StatusCode, Json<Instruction>), AppError> {
    caller.require(Caller::App, "create instructions")?;
    actor.user()?;
    let new = body(payload)?.normalized().map_err(AppError::BadRequest)?;

    // Check the accounts and insert in one transaction, so the accounts can't change in between.
    let mut tx = s.db.begin().await?;
    let parties = Parties {
        kind: new.kind,
        currency: &new.currency,
        amount_minor: new.amount_minor,
        debtor: &new.debtor_account,
        creditor: &new.creditor_account,
    };
    let rail = account_checks::check(&mut tx, &parties, Utc::now().date_naive())
        .await?
        .map_err(AppError::BadRequest)?;
    let row = sqlx::query_as::<_, Row>(
        "INSERT INTO payment_instructions
             (kind, amount_minor, currency, debtor_account, creditor_account, reference, rail)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING *",
    )
    .bind(new.kind.as_str())
    .bind(new.amount_minor)
    .bind(&new.currency)
    .bind(&new.debtor_account)
    .bind(&new.creditor_account)
    .bind(&new.reference)
    .bind(rail.as_str())
    .fetch_one(&mut *tx)
    .await?;
    let instruction = row.into_instruction()?;
    audit::record(
        &mut tx,
        &actor,
        "instruction.create",
        &format!("instruction {}", instruction.id),
        &format!(
            "{} of {} {} from {} to {}",
            instruction.kind,
            common::money::format_amount(instruction.amount_minor, &instruction.currency),
            instruction.currency,
            instruction.debtor_account,
            instruction.creditor_account
        ),
    )
    .await?;
    tx.commit().await?;
    tracing::info!(
        id = instruction.id,
        kind = %instruction.kind,
        rail = %instruction.rail,
        "instruction created"
    );
    Ok((StatusCode::CREATED, Json(instruction)))
}

#[derive(Deserialize)]
struct ListParams {
    kind: Option<InstructionKind>,
    status: Option<InstructionStatus>,
    limit: Option<i64>,
}

async fn list(
    State(s): State<AppState>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Vec<Instruction>>, AppError> {
    let Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    // NULL filter = "any", so one query covers every combination.
    let rows = sqlx::query_as::<_, Row>(
        "SELECT * FROM payment_instructions
         WHERE ($1::text IS NULL OR kind = $1)
           AND ($2::text IS NULL OR status = $2)
         ORDER BY id DESC
         LIMIT $3",
    )
    .bind(p.kind.map(InstructionKind::as_str))
    .bind(p.status.map(InstructionStatus::as_str))
    .bind(limit)
    .fetch_all(&s.db)
    .await?;
    let instructions = rows
        .into_iter()
        .map(Row::into_instruction)
        .collect::<Result<_, _>>()?;
    Ok(Json(instructions))
}

async fn fetch(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Instruction>, AppError> {
    let row = sqlx::query_as::<_, Row>("SELECT * FROM payment_instructions WHERE id = $1")
        .bind(id)
        .fetch_one(&s.db)
        .await?;
    Ok(Json(row.into_instruction()?))
}

/// Cancel a pending instruction, or record the bank's result (completed / failed) for a
/// submitted one. `FOR UPDATE` locks the instruction, so two concurrent requests can't
/// both change it. Accounts aren't re-checked: the money has already moved (or not) by
/// the time the bank replies.
async fn change_status(
    State(s): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<StatusChange>, JsonRejection>,
) -> Result<Json<Instruction>, AppError> {
    let next = body(payload)?.status;
    actor.user()?;
    match next {
        InstructionStatus::Submitted | InstructionStatus::Pending => {
            return Err(AppError::BadRequest(
                "status can only be changed to cancelled, completed or failed; instructions become submitted when the Settlement app sends their file"
                    .into(),
            ));
        }
        // The bank's answer arrives where the file went: the Settlement app.
        InstructionStatus::Completed | InstructionStatus::Failed => {
            caller.require(Caller::Settlement, "record a bank result")?
        }
        InstructionStatus::Cancelled => caller.require(Caller::App, "cancel instructions")?,
    }

    let mut tx = s.db.begin().await?;
    let current = lock(&mut tx, id).await?;
    if !current.status.can_become(next) {
        return Err(AppError::Conflict(refusal(id, current.status, next)));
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
        "UPDATE payment_instructions SET status = $1, updated_at = now()
         WHERE id = $2
         RETURNING *",
    )
    .bind(next.as_str())
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    audit::record(
        &mut tx,
        &actor,
        "instruction.status",
        &format!("instruction {id}"),
        &format!("{} → {next}", current.status),
    )
    .await?;
    tx.commit().await?;

    let instruction = row.into_instruction()?;
    tracing::info!(id, status = %next, "instruction status changed");
    Ok(Json(instruction))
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
