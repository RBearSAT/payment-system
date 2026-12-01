//! Settlement endpoints, used only by the Settlement app (they need `SETTLEMENT_TOKEN`;
//! see `auth.rs`):
//!
//! | Method | Path                               | What                                    |
//! |--------|------------------------------------|-----------------------------------------|
//! | GET    | `/settlement`                      | Pending counts per rail + latest batches |
//! | POST   | `/settlement/batches`              | Claim pending instructions on one rail  |
//! | GET    | `/settlement/batches/{id}`         | One batch and its entries (numbers masked, never sealed) |
//! | POST   | `/settlement/batches/{id}/written` | The file is in the outbox               |
//! | POST   | `/settlement/batches/{id}/release` | It couldn't be written: back to pending |
//! | GET    | `/settlement/reseal`               | Numbers still sealed under an old reference |
//! | POST   | `/settlement/reseal`               | Swap in the new seals, all in one transaction |
//! | GET    | `/settlement/rotation`             | What still uses a retired key (see `rotation.rs`) |
//! | POST   | `/settlement/rotation`             | Swap in the new seals and fingerprints, all at once |
//!
//! Claiming re-checks each instruction's accounts, moves the ones that pass to
//! `submitted` in a new batch, and returns them with both parties' details and **sealed**
//! numbers (base64). The Broker can't open those; only the Settlement app can. Shared
//! types and the flow: `crates/common/src/settlement.rs`.

use std::collections::{HashMap, HashSet};

use axum::{
    Extension, Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    middleware,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use common::{
    instructions::{Instruction, Rail},
    settlement::{
        Batch, BatchDetail, BatchEntry, BatchFinish, BatchReleased, BatchStatus, BatchWritten,
        Claim, ClaimRequest, CurrencyTotal, FINISH_BY_HAND_AFTER_MINUTES, FinishAction,
        ItemBindings, MAX_BATCH, Overview, RailCount, ResealItem, ResealList, Resealed,
        SettlementItem, Skipped, is_outbox_id,
    },
};
use sqlx::{AssertSqlSafe, PgConnection};

use crate::{
    AppState,
    account_checks::{self, Parties},
    accounts::{self, PUBLIC_COLUMNS},
    audit,
    auth::{self, Actor},
    bindings,
    error::AppError,
    instructions,
};

/// How many recent batches the overview lists.
const OVERVIEW_BATCHES: i64 = 50;
/// Claimed batches listed in the overview: far more than are ever left behind.
const MAX_CLAIMED_LISTED: i64 = 1_000;

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/settlement", get(overview))
        .route("/settlement/batches", post(claim))
        .route("/settlement/batches/{id}", get(batch_detail))
        .route("/settlement/batches/{id}/written", post(written))
        .route("/settlement/batches/{id}/release", post(release))
        .route("/settlement/batches/{id}/finish", post(finish))
        .route("/settlement/reseal", get(reseal_list).post(reseal))
        .route(
            "/settlement/rotation",
            get(crate::rotation::list).post(crate::rotation::swap),
        )
        .route("/settlement/nostro", get(nostro))
        // The web apps share the Broker's network but don't have this token, so they
        // can't claim batches or receive sealed numbers.
        .route_layer(middleware::from_fn_with_state(state, auth::settlement_only))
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
    correspondent_file_id: Option<String>,
    outbox: Option<String>,
    by_hand: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

/// Load batches (newest first) with their totals.
async fn load_batches(
    conn: &mut PgConnection,
    filter_id: Option<i64>,
    only_claimed: bool,
    limit: i64,
) -> Result<Vec<Batch>, AppError> {
    let rows = sqlx::query_as::<_, BatchRow>(
        "SELECT id, rail, status, instruction_count, file_name, file_sha256, error,
                correspondent_file_id, outbox, by_hand, created_at, updated_at
         FROM settlement_batches
         WHERE ($1::bigint IS NULL OR id = $1) AND (NOT $3 OR status = 'claimed')
         ORDER BY id DESC
         LIMIT $2",
    )
    .bind(filter_id)
    .bind(limit)
    .bind(only_claimed)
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
                correspondent_file_id: r.correspondent_file_id,
                outbox: r.outbox,
                by_hand: r.by_hand,
                created_at: r.created_at,
                updated_at: r.updated_at,
            })
        })
        .collect()
}

async fn load_batch(conn: &mut PgConnection, id: i64) -> Result<Batch, AppError> {
    load_batches(conn, Some(id), false, 1)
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
    let batches = load_batches(&mut conn, None, false, OVERVIEW_BATCHES).await?;
    // Every batch still claimed, however old: the Settlement app finishes the ones a
    // crash or a lost answer left behind.
    let claimed = load_batches(&mut conn, None, true, MAX_CLAIMED_LISTED).await?;
    Ok(Json(Overview {
        seal_key_id: s.keys.sealing.key_id_hex(),
        pending,
        batches,
        claimed,
    }))
}

// ---- GET /settlement/batches/{id} ----

/// One batch with its entries, each party named and masked as everywhere else: what the
/// file held, without opening anything.
async fn batch_detail(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<BatchDetail>, AppError> {
    let mut conn = s.db.acquire().await?;
    let batch = load_batches(&mut conn, Some(id), false, 1)
        .await?
        .pop()
        .ok_or(AppError::NotFound)?;
    let instructions = sqlx::query_as::<_, instructions::Row>(
        "SELECT * FROM payment_instructions WHERE batch_id = $1 ORDER BY id",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(instructions::Row::into_instruction)
    .collect::<Result<Vec<Instruction>, _>>()?;
    let refs: Vec<&str> = instructions
        .iter()
        .flat_map(|i| [i.debtor_account.as_str(), i.creditor_account.as_str()])
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let labels: HashMap<String, String> = sqlx::query_as::<_, accounts::Row>(AssertSqlSafe(
        format!("SELECT {PUBLIC_COLUMNS} FROM account_directory WHERE account_ref = ANY($1)"),
    ))
    .bind(&refs)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|r| {
        let a = r.into_account()?;
        Ok((a.account_ref.clone(), a.short_label()))
    })
    .collect::<Result<_, AppError>>()?;
    let label = |r: &str| labels.get(r).cloned().unwrap_or_else(|| r.to_string());
    let entries = instructions
        .into_iter()
        .map(|i| BatchEntry {
            debtor: label(&i.debtor_account),
            creditor: label(&i.creditor_account),
            instruction: i,
        })
        .collect();
    Ok(Json(BatchDetail { batch, entries }))
}

// ---- POST /settlement/batches ----

/// An account with its sealed number (`account_seals`): what goes into a settlement
/// party.
async fn claim(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<ClaimRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Claim>), AppError> {
    let req = body(payload)?;
    // A person, and an admin: see `on_its_own`.
    actor.require_admin("claim a batch")?;
    if !Rail::FILED.contains(&req.rail) {
        return Err(AppError::BadRequest(match req.rail {
            Rail::Card => "cards are bills now: the card rail has no file to write".into(),
            _ => "book transfers are posted on their date: there's no file to write".into(),
        }));
    }
    if req.outbox.as_deref().is_some_and(|o| !is_outbox_id(o)) {
        return Err(AppError::BadRequest(
            "outbox must be \"O-\" and 16 lowercase hex digits".into(),
        ));
    }
    let limit = req.limit.unwrap_or(MAX_BATCH);
    if !(1..=MAX_BATCH).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "limit must be between 1 and {MAX_BATCH}"
        )));
    }

    // Only what's due: its window opened (see sending.rs). Payments abroad get their rate
    // first; one that couldn't get it waits for the next file.
    let today = common::dates::today();
    crate::sending::fix_rates(&s, req.rail, today).await?;
    let mut tx = s.db.begin().await?;
    let mut skipped = Vec::new();
    let unrated: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM payment_instructions
         WHERE status = 'pending' AND rail = $1 AND sends_on <= $2 AND rate_fixed_at IS NULL
           AND rail IN ('bacs', 'sepa', 'wire')
         ORDER BY id",
    )
    .bind(req.rail.as_str())
    .bind(today)
    .fetch_all(&mut *tx)
    .await?;
    skipped.extend(unrated.into_iter().map(|id| {
        Skipped {
            instruction_id: id,
            reason: "its exchange rate couldn't be fixed yet (the correspondent didn't answer): \
                 it goes in the next file"
                .into(),
        }
    }));
    // SKIP LOCKED: two claims at once get different instructions instead of waiting.
    let pending: Vec<Instruction> = sqlx::query_as::<_, instructions::Row>(
        "SELECT * FROM payment_instructions
         WHERE status = 'pending' AND rail = $1 AND sends_on <= $3
           AND (rate_fixed_at IS NOT NULL OR rail NOT IN ('bacs', 'sepa', 'wire'))
         ORDER BY id
         LIMIT $2
         FOR UPDATE SKIP LOCKED",
    )
    .bind(req.rail.as_str())
    .bind(limit)
    .bind(today)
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
    for i in pending {
        let parties = Parties {
            kind: i.kind,
            currency: &i.currency,
            amount_minor: i.amount_minor,
            debtor: &i.debtor_account,
            creditor: &i.creditor_account,
            // Checked again for the Bank, not for whoever submitted it: an account given
            // to someone else since doesn't stop its file.
            only_owner: None,
        };
        match account_checks::evaluate(&parties, &accounts) {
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

    // Each one exactly as the Broker wrote it, parties and all (see bindings.rs), or left
    // out, pending, for an admin to look into.
    let refs: Vec<&str> = ok
        .iter()
        .flat_map(|i| [i.debtor_account.as_str(), i.creditor_account.as_str()])
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let parties = bindings::parties(&mut tx, Some(&refs)).await?;
    let party_bound = bindings::party_bindings(&mut tx, &refs).await?;
    let ids: Vec<i64> = ok.iter().map(|i| i.id).collect();
    let instruction_bound = bindings::instruction_bindings(&mut tx, &ids).await?;
    let mut checked = Vec::with_capacity(ok.len());
    for i in ok {
        let side = |r: &str| {
            parties
                .get(r)
                .map(|p| (p, party_bound.get(r).map(Vec::as_slice)))
        };
        let result = match (side(&i.debtor_account), side(&i.creditor_account)) {
            (Some(d), Some(c)) => bindings::check(
                &s.keys.binder,
                &i,
                instruction_bound.get(&i.id).map(Vec::as_slice),
                d,
                c,
            ),
            _ => Err("one of its accounts' details".to_string()),
        };
        match result {
            Ok(()) => checked.push(i),
            Err(what) => {
                tracing::error!(
                    instruction_id = i.id,
                    "left out of a batch: {what} isn't as the Broker wrote it"
                );
                audit::record(
                    &mut tx,
                    &actor,
                    "settlement.binding_failed",
                    &format!("instruction {}", i.id),
                    &format!(
                        "left out of the {} batch: {what} isn't as the Broker wrote it",
                        req.rail
                    ),
                )
                .await?;
                skipped.push(Skipped {
                    instruction_id: i.id,
                    reason: format!(
                        "{what} isn't as the Broker wrote it (its binding doesn't check): \
                         an admin must look into it"
                    ),
                });
            }
        }
    }
    // Its money, now it's sent: one without enough fails (see sending.rs).
    let ok = crate::sending::check_funds(&mut tx, checked).await?;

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
        "INSERT INTO settlement_batches (rail, instruction_count, outbox) VALUES ($1, $2, $3)
         RETURNING id",
    )
    .bind(req.rail.as_str())
    .bind(i32::try_from(ok.len()).map_err(|_| AppError::Internal("batch too large".into()))?)
    .bind(&req.outbox)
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
        let b64 = |b: Option<&Vec<u8>>| b.map(|b| sealing::to_base64(b)).unwrap_or_default();
        let bindings = ItemBindings {
            instruction: b64(instruction_bound.get(&i.id)),
            debtor: b64(party_bound.get(&i.debtor_account)),
            creditor: b64(party_bound.get(&i.creditor_account)),
        };
        items.push(SettlementItem {
            instruction: i,
            debtor,
            creditor,
            bindings,
        });
    }
    items.sort_by_key(|item| item.instruction.id);

    let batch = load_batch(&mut tx, batch_id).await?;
    audit::record(
        &mut tx,
        &actor,
        "settlement.claim",
        &format!("batch {batch_id}"),
        &format!(
            "{}: {} instructions, {} skipped",
            req.rail,
            items.len(),
            skipped.len()
        ),
    )
    .await?;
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
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<BatchWritten>, JsonRejection>,
) -> Result<Json<Batch>, AppError> {
    let w = body(payload)?;
    let actor = on_its_own(actor, "record a batch's file")?;
    check_file(&w)?;
    let mut tx = s.db.begin().await?;
    // Files that went to the correspondent carry its id for them; no others do.
    let rail: Rail =
        sqlx::query_scalar::<_, String>("SELECT rail FROM settlement_batches WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
            .parse()
            .map_err(AppError::Internal)?;
    match (&w.correspondent_file_id, rail.via_correspondent()) {
        (None, true) => {
            return Err(AppError::BadRequest(format!(
                "a {} file goes to the correspondent: give its correspondent_file_id",
                rail.label()
            )));
        }
        (Some(_), false) => {
            return Err(AppError::BadRequest(format!(
                "a {} file doesn't go to the correspondent",
                rail.label()
            )));
        }
        (Some(f), true)
            if f.is_empty()
                || f.len() > 64
                || !f.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') =>
        {
            return Err(AppError::BadRequest(
                "correspondent_file_id must be 1-64 letters, digits or '-'".into(),
            ));
        }
        _ => {}
    }
    let updated = sqlx::query_scalar::<_, i64>(
        "UPDATE settlement_batches
         SET status = 'written', file_name = $2, file_sha256 = $3,
             correspondent_file_id = $4, updated_at = now()
         WHERE id = $1 AND status = 'claimed' AND (outbox IS NULL OR outbox = $5)
         RETURNING id",
    )
    .bind(id)
    .bind(&w.file_name)
    .bind(&w.file_sha256)
    .bind(&w.correspondent_file_id)
    .bind(&w.outbox)
    .fetch_optional(&mut *tx)
    .await?;
    let batch = load_batch(&mut tx, id).await?;
    if updated.is_none() {
        return Err(not_finished(&batch, "marked written"));
    }
    audit::record(
        &mut tx,
        &actor,
        "settlement.written",
        &format!("batch {id}"),
        &match &w.correspondent_file_id {
            Some(f) => format!("file {}, sent to the correspondent as {f}", w.file_name),
            None => format!("file {}", w.file_name),
        },
    )
    .await?;
    tx.commit().await?;
    tracing::info!(batch_id = id, file = %w.file_name, "settlement file written");
    Ok(Json(batch))
}

/// Why batch `b` wasn't marked written or released: it isn't claimed, or another
/// outbox claimed it (and only the app with that outbox knows whether its file exists).
fn not_finished(b: &Batch, what: &str) -> AppError {
    match (&b.outbox, b.status) {
        (Some(o), BatchStatus::Claimed) => AppError::Conflict(format!(
            "batch {} was claimed by outbox {o}: only the Settlement app with that outbox can say whether its file was written, so only it finishes the batch",
            b.id
        )),
        _ => AppError::Conflict(format!(
            "batch {} is {} and can't be {what}",
            b.id, b.status
        )),
    }
}

/// The person the Settlement app acts for, or, when it names no one, the app itself:
/// finishing a batch left claimed (see the app's `recover.rs`) happens in the
/// background, for no one in particular, and is logged as `settlement-app`.
/// A person it names must be an admin: settlement is for admins (the Settlement app
/// lets no one else in, and the Broker doesn't take its word for it).
fn on_its_own(actor: Actor, what: &str) -> Result<Actor, AppError> {
    if actor.is_named() {
        actor.require_admin(what)?;
        Ok(actor)
    } else {
        Ok(Actor::service(actor.caller, "settlement-app"))
    }
}

// ---- POST /settlement/batches/{id}/release ----

async fn release(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<BatchReleased>, JsonRejection>,
) -> Result<Json<Batch>, AppError> {
    let r = body(payload)?;
    let actor = on_its_own(actor, "release a batch")?;
    let error = r.error.trim();
    let error = if error.is_empty() {
        "unknown error"
    } else {
        error
    };
    let mut tx = s.db.begin().await?;
    let updated = sqlx::query_scalar::<_, i64>(
        "UPDATE settlement_batches SET status = 'released', error = $2, updated_at = now()
         WHERE id = $1 AND status = 'claimed' AND (outbox IS NULL OR outbox = $3)
         RETURNING id",
    )
    .bind(id)
    .bind(error.chars().take(500).collect::<String>())
    .bind(&r.outbox)
    .fetch_optional(&mut *tx)
    .await?;
    if updated.is_none() {
        let batch = load_batch(&mut tx, id).await?;
        return Err(not_finished(&batch, "released"));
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
    audit::record(
        &mut tx,
        &actor,
        "settlement.release",
        &format!("batch {id}"),
        &format!("{back} instructions back to pending: {error}"),
    )
    .await?;
    tx.commit().await?;
    tracing::warn!(batch_id = id, instructions = back, %error, "settlement batch released");
    Ok(Json(batch))
}

// ---- POST /settlement/batches/{id}/finish ----

/// An admin finishes a batch claimed by another outbox, one that's gone: released, or
/// written (`by_hand`, without the file's hash). The Settlement app has asked the
/// correspondent first, abroad, and the admin confirmed it for ACH and checks.
async fn finish(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<BatchFinish>, JsonRejection>,
) -> Result<Json<Batch>, AppError> {
    let f = body(payload)?;
    if !actor.is_named() || !actor.is_admin() {
        return Err(AppError::Forbidden(
            "only an admin finishes a batch by hand".into(),
        ));
    }
    let reason = f.reason.trim();
    if reason.is_empty() || reason.chars().count() > 300 {
        return Err(AppError::BadRequest(
            "give a reason (at most 300 characters)".into(),
        ));
    }
    let mut tx = s.db.begin().await?;
    let (rail, status, outbox, claimed_minutes): (String, String, Option<String>, f64) =
        sqlx::query_as(
            "SELECT rail, status, outbox,
                    EXTRACT(EPOCH FROM now() - updated_at)::float8 / 60
             FROM settlement_batches WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    let rail: Rail = rail.parse().map_err(AppError::Internal)?;
    if status != "claimed" {
        return Err(AppError::Conflict(format!(
            "batch {id} is {status}: there's nothing to finish"
        )));
    }
    if outbox.as_deref() != Some(f.claimed_by.as_str()) {
        return Err(AppError::Conflict(format!(
            "batch {id} isn't claimed by outbox {}: look again",
            f.claimed_by
        )));
    }
    if claimed_minutes < FINISH_BY_HAND_AFTER_MINUTES as f64 {
        return Err(AppError::Conflict(format!(
            "batch {id} was claimed less than {FINISH_BY_HAND_AFTER_MINUTES} minutes ago: its \
             outbox may still be at work"
        )));
    }
    let back = match f.action {
        FinishAction::Release => {
            if f.file_name.is_some() || f.correspondent_file_id.is_some() {
                return Err(AppError::BadRequest("a released batch has no file".into()));
            }
            sqlx::query(
                "UPDATE settlement_batches
                 SET status = 'released', error = $2, by_hand = true, updated_at = now()
                 WHERE id = $1",
            )
            .bind(id)
            .bind(format!("released by hand: {reason}"))
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE payment_instructions
                 SET status = 'pending', batch_id = NULL, updated_at = now()
                 WHERE batch_id = $1 AND status = 'submitted'",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
        }
        FinishAction::Written => {
            match (
                &f.file_name,
                &f.correspondent_file_id,
                rail.via_correspondent(),
            ) {
                (Some(name), Some(file_id), true) => {
                    if !name.starts_with(&common::correspondent::batch_prefix(rail, id)) {
                        return Err(AppError::BadRequest(format!(
                            "{name} isn't batch {id}'s file"
                        )));
                    }
                    if file_id.is_empty()
                        || file_id.len() > 64
                        || !file_id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    {
                        return Err(AppError::BadRequest(
                            "correspondent_file_id must be 1-64 letters, digits or '-'".into(),
                        ));
                    }
                }
                (_, _, true) => {
                    return Err(AppError::BadRequest(format!(
                        "a {} file goes to the correspondent: give the file it has and its id",
                        rail.label()
                    )));
                }
                (_, Some(_), false) => {
                    return Err(AppError::BadRequest(format!(
                        "a {} file doesn't go to the correspondent",
                        rail.label()
                    )));
                }
                (_, None, false) => {}
            }
            if f.file_name.as_deref().is_some_and(|n| {
                n.is_empty()
                    || !n
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            }) {
                return Err(AppError::BadRequest("that isn't a file name".into()));
            }
            sqlx::query(
                "UPDATE settlement_batches
                 SET status = 'written', file_name = $2, correspondent_file_id = $3,
                     by_hand = true, updated_at = now()
                 WHERE id = $1",
            )
            .bind(id)
            .bind(&f.file_name)
            .bind(&f.correspondent_file_id)
            .execute(&mut *tx)
            .await?;
            0
        }
    };
    let what = match (f.action, back) {
        (FinishAction::Release, n) => format!("released, {n} instructions back to pending"),
        (FinishAction::Written, _) => match &f.correspondent_file_id {
            Some(c) => format!("marked written (the correspondent has it as {c})"),
            None => "marked written".to_string(),
        },
    };
    audit::record(
        &mut tx,
        &actor,
        "settlement.finish_by_hand",
        &format!("batch {id}"),
        &format!("{what}, for outbox {}: {reason}", f.claimed_by),
    )
    .await?;
    let batch = load_batch(&mut tx, id).await?;
    tx.commit().await?;
    tracing::warn!(batch_id = id, action = ?f.action, %reason, "settlement batch finished by hand");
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
    fn file_details() {
        let ok = BatchWritten {
            file_name: "ach-000001-20261126T101500.ach".into(),
            file_sha256: "a".repeat(64),
            correspondent_file_id: None,
            outbox: None,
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
                correspondent_file_id: None,
                outbox: None,
            };
            assert!(check_file(&w).is_err(), "{name}");
        }
    }
}

// ---- Re-sealing ----
//
// Accounts carried over from before the account families became EXT-, but their numbers
// are still sealed under the old ACC- reference (`sealed_ref`): the Broker can't open
// them to seal them again. The Settlement app can: it fetches them here, opens each one,
// seals it under its new reference, checks the new seal opens to the same number, and
// sends them all back, which swaps them in one transaction. Fingerprints aren't
// touched, so duplicates are still recognized.

#[derive(sqlx::FromRow)]
struct ResealRow {
    account_ref: String,
    sealed_ref: String,
    number_sealed: Vec<u8>,
}

async fn waiting_for_reseal(
    conn: &mut PgConnection,
    lock: bool,
) -> Result<Vec<ResealRow>, AppError> {
    let sql = if lock {
        "SELECT account_ref, sealed_ref, number_sealed FROM external_accounts
         WHERE sealed_ref <> account_ref ORDER BY id FOR UPDATE"
    } else {
        "SELECT account_ref, sealed_ref, number_sealed FROM external_accounts
         WHERE sealed_ref <> account_ref ORDER BY id"
    };
    Ok(sqlx::query_as::<_, ResealRow>(sql).fetch_all(conn).await?)
}

async fn reseal_list(State(s): State<AppState>) -> Result<Json<ResealList>, AppError> {
    let mut conn = s.db.acquire().await?;
    let items = waiting_for_reseal(&mut conn, false)
        .await?
        .into_iter()
        .map(|r| ResealItem {
            account_ref: r.account_ref,
            sealed_ref: r.sealed_ref,
            number_sealed: sealing::to_base64(&r.number_sealed),
        })
        .collect();
    Ok(Json(ResealList { items }))
}

async fn reseal(
    State(s): State<AppState>,
    Extension(caller): Extension<auth::Caller>,
    payload: Result<Json<ResealList>, JsonRejection>,
) -> Result<Json<Resealed>, AppError> {
    let new = body(payload)?;
    // Settlement does this when it starts, for no one in particular.
    let actor = Actor::service(caller, "settlement-app");
    let mut tx = s.db.begin().await?;
    let waiting = waiting_for_reseal(&mut tx, true).await?;
    // Exactly the accounts still waiting, each with the old reference it replaces: if
    // anything changed since Settlement asked, it asks again.
    let mut expected: Vec<(&str, &str)> = waiting
        .iter()
        .map(|r| (r.account_ref.as_str(), r.sealed_ref.as_str()))
        .collect();
    let mut sent: Vec<(&str, &str)> = new
        .items
        .iter()
        .map(|i| (i.account_ref.as_str(), i.sealed_ref.as_str()))
        .collect();
    expected.sort_unstable();
    sent.sort_unstable();
    if expected != sent {
        return Err(AppError::Conflict(format!(
            "{} accounts are waiting to be re-sealed, and these aren't them: fetch them again",
            expected.len()
        )));
    }
    let renamed: Vec<String> = new.items.iter().map(|i| i.account_ref.clone()).collect();
    let checked = bindings::check_parties(&mut tx, &s.keys.binder, &renamed).await?;
    for item in &new.items {
        let sealed = sealing::from_base64(&item.number_sealed)
            .ok()
            .filter(|b| b.len() > 41)
            .ok_or_else(|| {
                AppError::BadRequest(format!("the new seal for {} isn't valid", item.account_ref))
            })?;
        sqlx::query(
            "UPDATE external_accounts
             SET number_sealed = $1, sealed_ref = account_ref, updated_at = now()
             WHERE account_ref = $2 AND sealed_ref = $3",
        )
        .bind(&sealed)
        .bind(&item.account_ref)
        .bind(&item.sealed_ref)
        .execute(&mut *tx)
        .await?;
    }
    checked.rebind(&mut tx, &s.keys.binder).await?;
    let count = new.items.len();
    if count > 0 {
        audit::record(
            &mut tx,
            &actor,
            "account.reseal",
            "external accounts",
            &format!("{count} account numbers sealed under their EXT- references"),
        )
        .await?;
    }
    tx.commit().await?;
    tracing::info!(count, "account numbers re-sealed");
    Ok(Json(Resealed { count }))
}

// ---- GET /settlement/nostro ----

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NostroParams {
    /// Lines posted at or after this (the correspondent statement's start).
    since: DateTime<Utc>,
}

/// What the ledger moved through the nostro accounts since `since`, for the Settlement
/// app to check against the correspondent's statement.
async fn nostro(
    State(s): State<AppState>,
    params: Result<axum::extract::Query<NostroParams>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<common::settlement::NostroLedger>, AppError> {
    use common::settlement::{MAX_NOSTRO_LINES, NostroLedger, NostroLine};
    let axum::extract::Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let mut conn = s.db.acquire().await?;
    let rows = sqlx::query_as::<_, (DateTime<Utc>, i64, String, i64)>(
        "SELECT e.at, e.instruction_id, l.currency, -l.amount_minor
         FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id
         WHERE l.account LIKE 'GL:nostro:%' AND e.at >= $1 AND e.instruction_id IS NOT NULL
         ORDER BY l.id
         LIMIT $2",
    )
    .bind(p.since)
    .bind(MAX_NOSTRO_LINES + 1)
    .fetch_all(&mut *conn)
    .await?;
    let truncated = rows.len() as i64 > MAX_NOSTRO_LINES;
    let lines = rows
        .into_iter()
        .take(MAX_NOSTRO_LINES as usize)
        .map(|(at, instruction_id, currency, amount_minor)| NostroLine {
            at,
            instruction_id,
            currency,
            amount_minor,
        })
        .collect();
    let fx_gain_loss_minor =
        crate::ledger::posted(&mut conn, crate::ledger::GL_FX_GAIN_LOSS).await?;
    Ok(Json(NostroLedger {
        lines,
        truncated,
        fx_gain_loss_minor,
    }))
}
