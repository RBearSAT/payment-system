//! Payment-instruction endpoints:
//!
//! | Method | Path                 | What                                             |
//! |--------|----------------------|--------------------------------------------------|
//! | POST   | `/instructions`      | Create one (starts `pending`)                    |
//! | GET    | `/instructions`      | List, newest first; `?kind=&status=&limit=`      |
//! | GET    | `/instructions/{id}` | Fetch one                                        |
//! | PATCH  | `/instructions/{id}` | Change status: `{"status": "completed"}` etc.    |
//!
//! There's deliberately no DELETE: financial records are cancelled, never removed.
//!
//! Both accounts must exist, be active and hold the instruction's currency, both when
//! it's created and when it's completed (see `account_checks.rs`).

use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
    routing::get,
};
use chrono::{DateTime, Utc};
use common::instructions::{
    Instruction, InstructionKind, InstructionStatus, NewInstruction, StatusChange,
};
use serde::Deserialize;

use crate::{
    AppState,
    account_checks::{self, Parties},
    error::AppError,
};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/instructions", get(list).post(create))
        .route("/instructions/{id}", get(fetch).patch(change_status))
}

/// A row as stored: kind and status are TEXT, parsed into enums by `into_instruction`.
#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    kind: String,
    status: String,
    amount_minor: i64,
    currency: String,
    debtor_account: String,
    creditor_account: String,
    reference: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl Row {
    fn into_instruction(self) -> Result<Instruction, AppError> {
        Ok(Instruction {
            id: self.id,
            kind: self.kind.parse().map_err(AppError::Internal)?,
            status: self.status.parse().map_err(AppError::Internal)?,
            amount_minor: self.amount_minor,
            currency: self.currency,
            debtor_account: self.debtor_account,
            creditor_account: self.creditor_account,
            reference: self.reference,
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
    payload: Result<Json<NewInstruction>, JsonRejection>,
) -> Result<(StatusCode, Json<Instruction>), AppError> {
    let new = body(payload)?.normalized().map_err(AppError::BadRequest)?;

    // Check the accounts and insert in one transaction, so the accounts can't change in between.
    let mut tx = s.db.begin().await?;
    let parties = Parties {
        kind: new.kind,
        currency: &new.currency,
        debtor: &new.debtor_account,
        creditor: &new.creditor_account,
    };
    if let Some(reason) = account_checks::check(&mut tx, &parties).await? {
        return Err(AppError::BadRequest(reason));
    }
    let row = sqlx::query_as::<_, Row>(
        "INSERT INTO payment_instructions
             (kind, amount_minor, currency, debtor_account, creditor_account, reference)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING *",
    )
    .bind(new.kind.as_str())
    .bind(new.amount_minor)
    .bind(&new.currency)
    .bind(&new.debtor_account)
    .bind(&new.creditor_account)
    .bind(&new.reference)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let instruction = row.into_instruction()?;
    tracing::info!(
        id = instruction.id,
        kind = %instruction.kind,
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

/// Move a pending instruction to a final status. Completing re-checks the accounts
/// (one may have been frozen or closed since); failing or cancelling never needs to.
///
/// It all runs in one transaction: `FOR UPDATE` locks the instruction, so two concurrent
/// requests can't both change it, and the account check locks the accounts too.
async fn change_status(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    payload: Result<Json<StatusChange>, JsonRejection>,
) -> Result<Json<Instruction>, AppError> {
    let next = body(payload)?.status;
    if !next.is_final() {
        return Err(AppError::BadRequest(format!(
            "status can only be changed to a final state: {}",
            final_states()
        )));
    }

    let mut tx = s.db.begin().await?;
    let current =
        sqlx::query_as::<_, Row>("SELECT * FROM payment_instructions WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
            .into_instruction()?;

    if !current.status.can_become(next) {
        return Err(AppError::Conflict(format!(
            "instruction {id} is already {} and can't change",
            current.status
        )));
    }
    if next == InstructionStatus::Completed {
        let parties = Parties {
            kind: current.kind,
            currency: &current.currency,
            debtor: &current.debtor_account,
            creditor: &current.creditor_account,
        };
        if let Some(reason) = account_checks::check(&mut tx, &parties).await? {
            return Err(AppError::Conflict(format!("can't complete: {reason}")));
        }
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
    tx.commit().await?;

    let instruction = row.into_instruction()?;
    tracing::info!(id, status = %next, "instruction status changed");
    Ok(Json(instruction))
}

fn final_states() -> String {
    InstructionStatus::ALL
        .iter()
        .filter(|s| s.is_final())
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}
