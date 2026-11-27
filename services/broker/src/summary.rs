//! `GET /summary`: headline numbers for the Money hub, counted in the database rather
//! than by fetching every record. Web apps only (`APP_TOKEN`).

use axum::{Json, Router, extract::State, middleware, routing::get};
use common::broker::{AccountCount, CompletedVolume, InstructionCount, Summary};

use crate::{AppState, auth, error::AppError};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/summary", get(summary))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

async fn summary(State(s): State<AppState>) -> Result<Json<Summary>, AppError> {
    let instructions = sqlx::query_as::<_, (String, String, i64)>(
        "SELECT kind, status, COUNT(*) FROM payment_instructions GROUP BY kind, status",
    )
    .fetch_all(&s.db)
    .await?
    .into_iter()
    .map(|(kind, status, count)| {
        Ok(InstructionCount {
            kind: parse(kind)?,
            status: parse(status)?,
            count,
        })
    })
    .collect::<Result<_, AppError>>()?;

    // SUM of BIGINT is NUMERIC in Postgres; cast back (amounts are capped well below the limit).
    let completed_volumes = sqlx::query_as::<_, (String, String, i64)>(
        "SELECT kind, currency, SUM(amount_minor)::bigint FROM payment_instructions
         WHERE status = 'completed'
         GROUP BY kind, currency",
    )
    .fetch_all(&s.db)
    .await?
    .into_iter()
    .map(|(kind, currency, amount_minor)| {
        Ok(CompletedVolume {
            kind: parse(kind)?,
            currency,
            amount_minor,
        })
    })
    .collect::<Result<_, AppError>>()?;

    let accounts = sqlx::query_as::<_, (String, String, i64)>(
        "SELECT family, status, COUNT(*) FROM account_directory GROUP BY family, status",
    )
    .fetch_all(&s.db)
    .await?
    .into_iter()
    .map(|(family, status, count)| {
        Ok(AccountCount {
            family: parse(family)?,
            status: parse(status)?,
            count,
        })
    })
    .collect::<Result<_, AppError>>()?;

    let files_written = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM settlement_batches WHERE status = 'written'",
    )
    .fetch_one(&s.db)
    .await?;

    Ok(Json(Summary {
        instructions,
        completed_volumes,
        accounts,
        files_written,
    }))
}

/// Parse a stored TEXT value (kind or status) into its enum.
fn parse<T: std::str::FromStr<Err = String>>(value: String) -> Result<T, AppError> {
    value.parse().map_err(AppError::Internal)
}
