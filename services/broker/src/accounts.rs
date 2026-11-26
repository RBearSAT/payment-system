//! Account endpoints:
//!
//! | Method | Path             | What                                                   |
//! |--------|------------------|--------------------------------------------------------|
//! | POST   | `/accounts`      | Open one (starts `active`); 409 if the number exists   |
//! | GET    | `/accounts`      | List, newest first; `?status=&limit=`                  |
//! | GET    | `/accounts/{id}` | Fetch one                                              |
//! | PATCH  | `/accounts/{id}` | Change status: `{"status": "frozen"}` etc.             |
//!
//! There's deliberately no DELETE: accounts are closed, never removed.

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
use common::accounts::{Account, AccountStatus, AccountStatusChange, NewAccount};
use serde::Deserialize;

use crate::{AppState, error::AppError};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/accounts", get(list).post(create))
        .route("/accounts/{id}", get(fetch).patch(change_status))
}

/// A row as stored: status is TEXT, parsed into the enum by `into_account`.
#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    number: String,
    name: String,
    currency: String,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl Row {
    fn into_account(self) -> Result<Account, AppError> {
        Ok(Account {
            id: self.id,
            number: self.number,
            name: self.name,
            currency: self.currency,
            status: self.status.parse().map_err(AppError::Internal)?,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

async fn create(
    State(s): State<AppState>,
    payload: Result<Json<NewAccount>, JsonRejection>,
) -> Result<(StatusCode, Json<Account>), AppError> {
    let Json(new) = payload.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let new = new.normalized().map_err(AppError::BadRequest)?;
    let row = sqlx::query_as::<_, Row>(
        "INSERT INTO accounts (number, name, currency) VALUES ($1, $2, $3) RETURNING *",
    )
    .bind(&new.number)
    .bind(&new.name)
    .bind(&new.currency)
    .fetch_one(&s.db)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref db) if db.is_unique_violation() => {
            AppError::Conflict(format!("account number {} already exists", new.number))
        }
        other => other.into(),
    })?;
    let account = row.into_account()?;
    tracing::info!(id = account.id, number = %account.number, "account opened");
    Ok((StatusCode::CREATED, Json(account)))
}

#[derive(Deserialize)]
struct ListParams {
    status: Option<AccountStatus>,
    limit: Option<i64>,
}

async fn list(
    State(s): State<AppState>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Vec<Account>>, AppError> {
    let Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let rows = sqlx::query_as::<_, Row>(
        "SELECT * FROM accounts
         WHERE ($1::text IS NULL OR status = $1)
         ORDER BY id DESC
         LIMIT $2",
    )
    .bind(p.status.map(AccountStatus::as_str))
    .bind(limit)
    .fetch_all(&s.db)
    .await?;
    let accounts = rows
        .into_iter()
        .map(Row::into_account)
        .collect::<Result<_, _>>()?;
    Ok(Json(accounts))
}

async fn fetch(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Json<Account>, AppError> {
    let row = sqlx::query_as::<_, Row>("SELECT * FROM accounts WHERE id = $1")
        .bind(id)
        .fetch_one(&s.db)
        .await?;
    Ok(Json(row.into_account()?))
}

/// Change an account's status if the lifecycle allows it. The update only applies when the
/// current status is one `next` may come from, so the check and the change are one
/// atomic step and concurrent requests can't both win.
async fn change_status(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    payload: Result<Json<AccountStatusChange>, JsonRejection>,
) -> Result<Json<Account>, AppError> {
    let Json(change) = payload.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let next = change.status;
    let from: Vec<&str> = AccountStatus::allowed_from(next)
        .into_iter()
        .map(AccountStatus::as_str)
        .collect();

    let updated = sqlx::query_as::<_, Row>(
        "UPDATE accounts SET status = $1, updated_at = now()
         WHERE id = $2 AND status = ANY($3)
         RETURNING *",
    )
    .bind(next.as_str())
    .bind(id)
    .bind(&from)
    .fetch_optional(&s.db)
    .await?;

    match updated {
        Some(row) => {
            let account = row.into_account()?;
            tracing::info!(id, status = %next, "account status changed");
            Ok(Json(account))
        }
        // Nothing updated: either it doesn't exist (404) or the move isn't allowed (409).
        None => {
            let current =
                sqlx::query_scalar::<_, String>("SELECT status FROM accounts WHERE id = $1")
                    .bind(id)
                    .fetch_one(&s.db)
                    .await?;
            Err(AppError::Conflict(if current == next.as_str() {
                format!("account {id} is already {current}")
            } else {
                format!("account {id} is {current} and can't become {next}")
            }))
        }
    }
}
