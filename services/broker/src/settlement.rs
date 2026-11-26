//! Settlement endpoints, used only by the Settlement app (they need its token):
//!
//! | Method | Path                               | What                                    |
//! |--------|------------------------------------|-----------------------------------------|
//! | GET    | `/settlement`                      | Pending counts per rail + latest batches |
//! | POST   | `/settlement/batches`              | Claim pending instructions on one rail  |
//! | POST   | `/settlement/batches/{id}/written` | The file is in the outbox               |
//! | POST   | `/settlement/batches/{id}/release` | It couldn't be written: back to pending |
//!
//! Claiming re-checks each instruction's accounts, moves the ones that pass to
//! `submitted` in a new batch, and returns them with both parties' details and **sealed**
//! numbers (base64). The Broker can't open those; only the Settlement app can. Shared
//! types and the flow: `crates/common/src/settlement.rs`.

use std::collections::{HashMap, HashSet};

use axum::{
    Json, Router,
    extract::{Path, Request, State, rejection::JsonRejection},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use common::{
    instructions::Instruction,
    settlement::{
        AUTH_SCHEME, Batch, BatchReleased, BatchWritten, Claim, ClaimRequest, CurrencyTotal,
        MAX_BATCH, Overview, RailCount, SettlementItem, SettlementParty, Skipped,
    },
};
use sqlx::PgConnection;

use crate::{
    AppState,
    account_checks::{self, Parties},
    accounts::{self, PUBLIC_COLUMNS},
    error::AppError,
    instructions,
};

/// How many recent batches the overview lists.
const OVERVIEW_BATCHES: i64 = 50;

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/settlement", get(overview))
        .route("/settlement/batches", post(claim))
        .route("/settlement/batches/{id}/written", post(written))
        .route("/settlement/batches/{id}/release", post(release))
        .route_layer(middleware::from_fn_with_state(state, require_token))
}

/// Every settlement endpoint needs `Authorization: Bearer <SETTLEMENT_TOKEN>`. The web
/// apps share the Broker's network but don't have the token, so they can't claim
/// batches or receive sealed numbers.
async fn require_token(
    State(s): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let given = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix(AUTH_SCHEME))
        .map(str::trim)
        .unwrap_or("");
    if !constant_time_eq(given.as_bytes(), s.keys.settlement_token.as_bytes()) {
        tracing::warn!(path = %request.uri().path(), "settlement request without a valid token");
        return Err(AppError::Unauthorized);
    }
    Ok(next.run(request).await)
}

/// Compare without stopping at the first difference, so timing doesn't leak the token.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() || b.is_empty() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, AppError> {
    payload
        .map(|Json(v)| v)
        .map_err(|e| AppError::BadRequest(e.body_text()))
}

// ---- Batches ----

#[derive(sqlx::FromRow)]
struct BatchRow {
    id: i64,
    rail: String,
    status: String,
    instruction_count: i32,
    file_name: Option<String>,
    file_sha256: Option<String>,
    error: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

/// Load batches (newest first) with their totals.
async fn load_batches(
    conn: &mut PgConnection,
    filter_id: Option<i64>,
    limit: i64,
) -> Result<Vec<Batch>, AppError> {
    let rows = sqlx::query_as::<_, BatchRow>(
        "SELECT id, rail, status, instruction_count, file_name, file_sha256, error,
                created_at, updated_at
         FROM settlement_batches
         WHERE ($1::bigint IS NULL OR id = $1)
         ORDER BY id DESC
         LIMIT $2",
    )
    .bind(filter_id)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let totals = sqlx::query_as::<_, (i64, String, i64)>(
        "SELECT batch_id, currency, amount_minor FROM settlement_batch_totals
         WHERE batch_id = ANY($1)
         ORDER BY currency",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;

    rows.into_iter()
        .map(|r| {
            Ok(Batch {
                id: r.id,
                rail: r.rail.parse().map_err(AppError::Internal)?,
                status: r.status.parse().map_err(AppError::Internal)?,
                instruction_count: r.instruction_count.into(),
                totals: totals
                    .iter()
                    .filter(|(b, _, _)| *b == r.id)
                    .map(|(_, currency, amount_minor)| CurrencyTotal {
                        currency: currency.clone(),
                        amount_minor: *amount_minor,
                    })
                    .collect(),
                file_name: r.file_name,
                file_sha256: r.file_sha256,
                error: r.error,
                created_at: r.created_at,
                updated_at: r.updated_at,
            })
        })
        .collect()
}

async fn load_batch(conn: &mut PgConnection, id: i64) -> Result<Batch, AppError> {
    load_batches(conn, Some(id), 1)
        .await?
        .pop()
        .ok_or(AppError::NotFound)
}

// ---- GET /settlement ----

async fn overview(State(s): State<AppState>) -> Result<Json<Overview>, AppError> {
    let mut conn = s.db.acquire().await?;
    let pending = sqlx::query_as::<_, (String, i64)>(
        "SELECT rail, COUNT(*) FROM payment_instructions WHERE status = 'pending' GROUP BY rail",
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|(rail, count)| {
        Ok(RailCount {
            rail: rail.parse().map_err(AppError::Internal)?,
            count,
        })
    })
    .collect::<Result<_, AppError>>()?;
    let batches = load_batches(&mut conn, None, OVERVIEW_BATCHES).await?;
    Ok(Json(Overview {
        seal_key_id: s.keys.sealing.key_id_hex(),
        pending,
        batches,
    }))
}

// ---- POST /settlement/batches ----

/// An account with its sealed number: what goes into a settlement party.
#[derive(sqlx::FromRow)]
struct SealedRow {
    #[sqlx(flatten)]
    account: accounts::Row,
    number_sealed: Vec<u8>,
}

async fn claim(
    State(s): State<AppState>,
    payload: Result<Json<ClaimRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Claim>), AppError> {
    let req = body(payload)?;
    let limit = req.limit.unwrap_or(MAX_BATCH);
    if !(1..=MAX_BATCH).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "limit must be between 1 and {MAX_BATCH}"
        )));
    }
    let today = Utc::now().date_naive();

    let mut tx = s.db.begin().await?;
    // SKIP LOCKED: two claims at once get different instructions instead of waiting.
    let pending: Vec<Instruction> = sqlx::query_as::<_, instructions::Row>(
        "SELECT * FROM payment_instructions
         WHERE status = 'pending' AND rail = $1
         ORDER BY id
         LIMIT $2
         FOR UPDATE SKIP LOCKED",
    )
    .bind(req.rail.as_str())
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(instructions::Row::into_instruction)
    .collect::<Result<_, _>>()?;

    // Re-check every instruction's accounts, locking them all at once (in a fixed order).
    let refs: Vec<&str> = pending
        .iter()
        .flat_map(|i| [i.debtor_account.as_str(), i.creditor_account.as_str()])
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let accounts = account_checks::load(&mut tx, &refs).await?;
    let mut ok = Vec::new();
    let mut skipped = Vec::new();
    for i in pending {
        let parties = Parties {
            kind: i.kind,
            currency: &i.currency,
            amount_minor: i.amount_minor,
            debtor: &i.debtor_account,
            creditor: &i.creditor_account,
        };
        match account_checks::evaluate(&parties, &accounts, today) {
            Ok(rail) if rail == req.rail => ok.push(i),
            Ok(rail) => skipped.push(Skipped {
                instruction_id: i.id,
                reason: format!("its accounts now need the {rail} rail"),
            }),
            Err(reason) => skipped.push(Skipped {
                instruction_id: i.id,
                reason,
            }),
        }
    }

    if ok.is_empty() {
        tx.commit().await?;
        return Ok((
            StatusCode::OK,
            Json(Claim {
                batch: None,
                items: Vec::new(),
                skipped,
            }),
        ));
    }

    let batch_id: i64 = sqlx::query_scalar(
        "INSERT INTO settlement_batches (rail, instruction_count) VALUES ($1, $2) RETURNING id",
    )
    .bind(req.rail.as_str())
    .bind(i32::try_from(ok.len()).map_err(|_| AppError::Internal("batch too large".into()))?)
    .fetch_one(&mut *tx)
    .await?;

    let mut totals: HashMap<&str, i64> = HashMap::new();
    for i in &ok {
        *totals.entry(i.currency.as_str()).or_default() += i.amount_minor;
    }
    for (currency, amount_minor) in &totals {
        sqlx::query(
            "INSERT INTO settlement_batch_totals (batch_id, currency, amount_minor)
             VALUES ($1, $2, $3)",
        )
        .bind(batch_id)
        .bind(currency)
        .bind(amount_minor)
        .execute(&mut *tx)
        .await?;
    }

    let ids: Vec<i64> = ok.iter().map(|i| i.id).collect();
    let submitted: Vec<Instruction> = sqlx::query_as::<_, instructions::Row>(
        "UPDATE payment_instructions
         SET status = 'submitted', batch_id = $1, updated_at = now()
         WHERE id = ANY($2)
         RETURNING *",
    )
    .bind(batch_id)
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(instructions::Row::into_instruction)
    .collect::<Result<_, _>>()?;

    // Both parties' details, with the sealed number (still sealed: the Broker can't open it).
    let party_refs: Vec<&str> = submitted
        .iter()
        .flat_map(|i| [i.debtor_account.as_str(), i.creditor_account.as_str()])
        .collect();
    let mut parties: HashMap<String, SettlementParty> = HashMap::new();
    for row in sqlx::query_as::<_, SealedRow>(&format!(
        "SELECT {PUBLIC_COLUMNS}, number_sealed FROM accounts WHERE account_ref = ANY($1)"
    ))
    .bind(&party_refs)
    .fetch_all(&mut *tx)
    .await?
    {
        let account = row.account.into_account()?;
        parties.insert(
            account.account_ref.clone(),
            SettlementParty {
                account_ref: account.account_ref,
                name: account.name,
                kind: account.kind,
                details: account.details,
                number_sealed: sealing::to_base64(&row.number_sealed),
            },
        );
    }
    let party = |r: &str| {
        parties
            .get(r)
            .cloned()
            .ok_or_else(|| AppError::Internal(format!("account {r} vanished during a claim")))
    };
    let mut items = Vec::with_capacity(submitted.len());
    for i in submitted {
        let debtor = party(&i.debtor_account)?;
        let creditor = party(&i.creditor_account)?;
        items.push(SettlementItem {
            instruction: i,
            debtor,
            creditor,
        });
    }
    items.sort_by_key(|item| item.instruction.id);

    let batch = load_batch(&mut tx, batch_id).await?;
    tx.commit().await?;
    tracing::info!(
        batch_id,
        rail = %req.rail,
        instructions = items.len(),
        skipped = skipped.len(),
        "settlement batch claimed"
    );
    Ok((
        StatusCode::CREATED,
        Json(Claim {
            batch: Some(batch),
            items,
            skipped,
        }),
    ))
}

// ---- POST /settlement/batches/{id}/written ----

fn check_file(w: &BatchWritten) -> Result<(), AppError> {
    let name_ok = !w.file_name.is_empty()
        && w.file_name.len() <= 200
        && w.file_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    let hash_ok = w.file_sha256.len() == 64
        && w.file_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !name_ok || !hash_ok {
        return Err(AppError::BadRequest(
            "file_name must be a plain file name and file_sha256 64 lowercase hex digits".into(),
        ));
    }
    Ok(())
}

async fn written(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    payload: Result<Json<BatchWritten>, JsonRejection>,
) -> Result<Json<Batch>, AppError> {
    let w = body(payload)?;
    check_file(&w)?;
    let mut tx = s.db.begin().await?;
    let updated = sqlx::query_scalar::<_, i64>(
        "UPDATE settlement_batches
         SET status = 'written', file_name = $2, file_sha256 = $3, updated_at = now()
         WHERE id = $1 AND status = 'claimed'
         RETURNING id",
    )
    .bind(id)
    .bind(&w.file_name)
    .bind(&w.file_sha256)
    .fetch_optional(&mut *tx)
    .await?;
    let batch = load_batch(&mut tx, id).await?;
    if updated.is_none() {
        return Err(AppError::Conflict(format!(
            "batch {id} is {} and can't be marked written",
            batch.status
        )));
    }
    tx.commit().await?;
    tracing::info!(batch_id = id, file = %w.file_name, "settlement file written");
    Ok(Json(batch))
}

// ---- POST /settlement/batches/{id}/release ----

async fn release(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    payload: Result<Json<BatchReleased>, JsonRejection>,
) -> Result<Json<Batch>, AppError> {
    let r = body(payload)?;
    let error = r.error.trim();
    let error = if error.is_empty() {
        "unknown error"
    } else {
        error
    };
    let mut tx = s.db.begin().await?;
    let updated = sqlx::query_scalar::<_, i64>(
        "UPDATE settlement_batches SET status = 'released', error = $2, updated_at = now()
         WHERE id = $1 AND status = 'claimed'
         RETURNING id",
    )
    .bind(id)
    .bind(error.chars().take(500).collect::<String>())
    .fetch_optional(&mut *tx)
    .await?;
    if updated.is_none() {
        let batch = load_batch(&mut tx, id).await?;
        return Err(AppError::Conflict(format!(
            "batch {id} is {} and can't be released",
            batch.status
        )));
    }
    let back = sqlx::query(
        "UPDATE payment_instructions SET status = 'pending', batch_id = NULL, updated_at = now()
         WHERE batch_id = $1 AND status = 'submitted'",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let batch = load_batch(&mut tx, id).await?;
    tx.commit().await?;
    tracing::warn!(batch_id = id, instructions = back, %error, "settlement batch released");
    Ok(Json(batch))
}

/// Whether a batch's file has been written (a submitted instruction can only be completed
/// or failed once it has).
pub async fn batch_written(conn: &mut PgConnection, batch_id: i64) -> Result<bool, AppError> {
    let status: String = sqlx::query_scalar("SELECT status FROM settlement_batches WHERE id = $1")
        .bind(batch_id)
        .fetch_one(conn)
        .await?;
    Ok(status == "written")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_comparison() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secreT", b"secret"));
        assert!(!constant_time_eq(b"secre", b"secret"));
        assert!(!constant_time_eq(b"", b""), "an empty token never matches");
    }

    #[test]
    fn file_details() {
        let ok = BatchWritten {
            file_name: "ach-000001-20261126T101500.ach".into(),
            file_sha256: "a".repeat(64),
        };
        assert!(check_file(&ok).is_ok());
        for (name, hash) in [
            ("../etc/passwd", "a".repeat(64)),
            ("x.ach", "A".repeat(64)),
            ("x.ach", "a".repeat(63)),
            ("", "a".repeat(64)),
        ] {
            let w = BatchWritten {
                file_name: name.into(),
                file_sha256: hash,
            };
            assert!(check_file(&w).is_err(), "{name}");
        }
    }
}
