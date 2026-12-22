//! The biller directory (`common::billers`):
//!
//! | Method | Path               | What                                                       |
//! |--------|--------------------|------------------------------------------------------------|
//! | GET    | `/v1/billers?q=`   | Up to 20 billers whose name contains `q` (2+ characters)   |
//! | GET    | `/v1/billers?mine=true` | The asker's own private billers (waiting for review)  |
//! | GET    | `/v1/billers?review=true` | Every private biller, likely copies first (admins)  |
//! | GET    | `/v1/billers`      | Every biller, by name; `?status=` (admins)                 |
//! | GET    | `/v1/billers/{id}` | One                                                        |
//! | POST   | `/v1/billers`      | Add one: anyone, paid by check; with `bank`, admins only   |
//! | PATCH  | `/v1/billers/{id}` | Correct it, add bank details, retire it (admins)           |
//! | POST   | `/v1/billers/{id}/merge` | Merge a private biller into a shared one (admins)    |
//!
//! Only the components call these, always for a signed-in person.
//!
//! **Only electronic billers are shared.** A biller without bank details is private to
//! whoever added it (`added_by`): nobody else finds it, fetches it or adds a bill with it,
//! and it never blocks anyone else adding the same one. Everyone sees active shared
//! billers' names, categories, addresses and how they're paid. Admins see every biller,
//! retired ones too, who added each private one, and their bank details (the number
//! masked: the Broker can't open it, it's sealed to the Settlement app's key under
//! `biller:<id>`).
//!
//! When an admin gives a biller bank details, it's **cleared for electronic payment**:
//! shared with everyone, `added_by` cleared (the audit log keeps who added it), and its
//! pending check payments, not yet in a check file, move to ACH, all in one transaction.
//! A private copy of a biller that's already shared is **merged** into it instead: its
//! bills move there (their pending payments to ACH) and it's retired.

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
use common::billers::{
    Biller, BillerBank, BillerCategory, BillerChange, BillerMerge, BillerStatus, MAX_RESULTS,
    MIN_QUERY_LEN, MailingAddress, NewBiller, NewBillerBank, PaidBy, ValidBillerBank, biller_name,
};
use serde::Deserialize;
use sqlx::PgConnection;

use crate::{
    AppState, audit,
    auth::{self, Actor},
    error::AppError,
    fingerprint_key,
};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/billers", get(list).post(create))
        .route("/v1/billers/{id}", get(fetch).patch(change))
        .route("/v1/billers/{id}/merge", axum::routing::post(merge))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

/// A row of `billers`, without the sealed number.
#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    name: String,
    category: String,
    address_line1: String,
    address_line2: String,
    city: String,
    state: String,
    postal_code: String,
    routing_number: Option<String>,
    account_type: Option<String>,
    number_masked: Option<String>,
    status: String,
    added_by: Option<String>,
    duplicate_of: Option<i64>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

/// `duplicate_of`: for a private biller, the active shared one with its name and ZIP code.
const COLUMNS: &str = "id, name, category, address_line1, address_line2, city, state, \
    postal_code, routing_number, account_type, number_masked, status, added_by, \
    (SELECT d.id FROM billers d \
      WHERE billers.added_by IS NOT NULL AND d.added_by IS NULL AND d.status = 'active' \
        AND lower(d.name) = lower(billers.name) AND d.postal_code = billers.postal_code) \
      AS duplicate_of, \
    created_at, updated_at";

/// Who is asking: what they may see of the directory.
#[derive(Clone, Copy)]
struct Viewer<'a> {
    user: &'a str,
    admin: bool,
}

impl<'a> Viewer<'a> {
    fn of(actor: &'a Actor) -> Result<Self, AppError> {
        Ok(Self {
            user: actor.user()?,
            admin: actor.is_admin(),
        })
    }
}

/// SQL: the biller is one `$user` may see (`$admin`: every one). Shared billers, and
/// private ones they added; to anyone else a private biller doesn't exist.
fn visible_to(user: &str, admin: &str) -> String {
    format!("({admin} OR (status = 'active' AND (added_by IS NULL OR added_by = {user})))")
}

impl Row {
    /// The biller as `actor` may see it: bank details and who added it for admins only.
    fn into_biller(self, admin: bool) -> Result<Biller, AppError> {
        let bad = |e: String| AppError::Internal(e);
        let bank = match (self.routing_number, self.account_type, self.number_masked) {
            (Some(routing_number), Some(t), Some(number_masked)) => Some(BillerBank {
                routing_number,
                account_type: t.parse().map_err(bad)?,
                number_masked,
            }),
            _ => None,
        };
        Ok(Biller {
            id: self.id,
            name: self.name,
            category: self.category.parse().map_err(bad)?,
            address: MailingAddress {
                line1: self.address_line1,
                line2: self.address_line2,
                city: self.city,
                state: self.state,
                postal_code: self.postal_code,
            },
            paid_by: if bank.is_some() {
                PaidBy::Ach
            } else {
                PaidBy::Check
            },
            status: self.status.parse().map_err(bad)?,
            bank: bank.filter(|_| admin),
            added_by: self.added_by.filter(|_| admin),
            duplicate_of: self.duplicate_of.filter(|_| admin),
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

fn body<T>(payload: Result<Json<T>, JsonRejection>, shape: &str) -> Result<T, AppError> {
    // Not the rejection's text: it can quote the value it choked on (an account number).
    payload
        .map(|Json(v)| v)
        .map_err(|_| AppError::BadRequest(format!("the body must be {shape}")))
}

// ---- GET /v1/billers ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    q: Option<String>,
    status: Option<BillerStatus>,
    #[serde(default)]
    mine: bool,
    #[serde(default)]
    review: bool,
}

/// `LIKE` text for `q`, its wildcards taken literally.
fn like_escaped(q: &str) -> String {
    q.to_lowercase()
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

async fn list(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Vec<Biller>>, AppError> {
    let Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let me = Viewer::of(&actor)?;
    if [p.q.is_some(), p.mine, p.review]
        .iter()
        .filter(|x| **x)
        .count()
        > 1
    {
        return Err(AppError::BadRequest(
            "ask for one of q, mine or review".into(),
        ));
    }
    // Users see active billers only.
    let status = match (me.admin, p.status) {
        (true, s) => s,
        (false, None | Some(BillerStatus::Active)) => Some(BillerStatus::Active),
        (false, Some(_)) => {
            return Err(AppError::Forbidden(
                "only admins may list retired billers".into(),
            ));
        }
    };
    let rows = if let Some(q) = p.q.as_deref().map(str::trim) {
        if q.chars().count() < MIN_QUERY_LEN {
            return Err(AppError::BadRequest(format!(
                "type at least {MIN_QUERY_LEN} characters of the biller's name"
            )));
        }
        if q.chars().count() > 60 {
            return Err(AppError::BadRequest(
                "that's longer than any biller's name".into(),
            ));
        }
        // No name has one, and Postgres refuses a null character outright.
        if q.chars().any(char::is_control) {
            return Err(AppError::BadRequest(
                "a biller's name has no control characters".into(),
            ));
        }
        let like = like_escaped(q);
        // Names that start with it first, then the others, each by name.
        sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM billers
             WHERE lower(name) LIKE '%' || $1 || '%' ESCAPE '\\'
               AND ($2::text IS NULL OR status = $2)
               AND {}
             ORDER BY lower(name) LIKE $1 || '%' ESCAPE '\\' DESC, lower(name), id
             LIMIT $3",
            visible_to("$4", "$5")
        )))
        .bind(&like)
        .bind(status.map(|s| s.as_str()))
        .bind(MAX_RESULTS)
        .bind(me.user)
        .bind(me.admin)
        .fetch_all(&s.db)
        .await?
    } else if p.mine {
        sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM billers
             WHERE added_by = $1 AND status = 'active'
             ORDER BY lower(name), id
             LIMIT 500"
        )))
        .bind(me.user)
        .fetch_all(&s.db)
        .await?
    } else if p.review {
        actor.require_admin("review private billers")?;
        // Likely copies of a shared biller first: they're merged rather than cleared.
        sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
            "SELECT * FROM (SELECT {COLUMNS} FROM billers
                            WHERE added_by IS NOT NULL AND status = 'active') r
             ORDER BY duplicate_of IS NULL, lower(name), postal_code, id
             LIMIT 500"
        )))
        .fetch_all(&s.db)
        .await?
    } else {
        actor.require_admin("list every biller (search by name instead)")?;
        sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM billers
             WHERE ($1::text IS NULL OR status = $1)
             ORDER BY lower(name), id
             LIMIT 500"
        )))
        .bind(status.map(|s| s.as_str()))
        .fetch_all(&s.db)
        .await?
    };
    let billers = rows
        .into_iter()
        .map(|r| r.into_biller(me.admin))
        .collect::<Result<_, _>>()?;
    Ok(Json(billers))
}

// ---- GET /v1/billers/{id} ----

/// One biller (in the caller's transaction, if any). A retired one, or someone else's
/// private one, is to a user as missing as one that doesn't exist.
async fn load(conn: &mut PgConnection, id: i64, me: Viewer<'_>) -> Result<Biller, AppError> {
    sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM billers WHERE id = $1 AND {}",
        visible_to("$2", "$3")
    )))
    .bind(id)
    .bind(me.user)
    .bind(me.admin)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::NotFound)?
    .into_biller(me.admin)
}

async fn fetch(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<Biller>, AppError> {
    let me = Viewer::of(&actor)?;
    let mut conn = s.db.acquire().await?;
    Ok(Json(load(&mut conn, id, me).await?))
}

// ---- POST /v1/billers ----

/// Bank details, checked, sealed and fingerprinted, ready to store for biller `id`.
struct SealedBank {
    valid: ValidBillerBank,
    sealed: Vec<u8>,
    masked: String,
    fingerprint: Vec<u8>,
}

fn seal_bank(
    s: &AppState,
    fp: &fingerprint_key::Active<'_>,
    id: i64,
    bank: NewBillerBank,
) -> Result<SealedBank, AppError> {
    let valid = bank.validate(&s.bank).map_err(AppError::BadRequest)?;
    let sealed = s
        .keys
        .sealing
        .seal(&format!("biller:{id}"), &valid.number)
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(SealedBank {
        masked: valid.number.masked(),
        fingerprint: fp.of(&valid.identity),
        sealed,
        valid,
    })
}

/// 409 for an active biller with this name and ZIP code that the asker can see (there's
/// at most one shared, and one private per person).
fn already_listed(name: &str, postal_code: &str, id: Option<i64>) -> AppError {
    AppError::Conflict(match id {
        Some(id) => format!("{name} at {postal_code} is already in the directory, as biller {id}"),
        None => format!("{name} at {postal_code} is already in the directory"),
    })
}

/// The active biller other than `except` with this name and ZIP code that a biller
/// added by `owner` would clash with: the shared one, and (for a private biller, `owner`
/// set) the private one `owner` already added. Someone else's private one never counts.
async fn listed(
    conn: &mut PgConnection,
    name: &str,
    postal_code: &str,
    owner: Option<&str>,
    except: Option<i64>,
) -> Result<Option<i64>, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM billers
         WHERE lower(name) = lower($1) AND postal_code = $2 AND status = 'active'
           AND (added_by IS NULL OR added_by = $3)
           AND ($4::bigint IS NULL OR id <> $4)
         ORDER BY added_by IS NOT NULL
         LIMIT 1",
    )
    .bind(name)
    .bind(postal_code)
    .bind(owner)
    .bind(except)
    .fetch_optional(conn)
    .await?)
}

/// Insert a biller (bank details optional) added by `user`, returning its id. With bank
/// details it's shared and belongs to no one; without, it's private to `user`.
async fn insert(
    s: &AppState,
    conn: &mut PgConnection,
    new: NewBiller,
    user: &str,
) -> Result<i64, AppError> {
    let added_by = new.bank.is_none().then_some(user);
    if let Some(existing) =
        listed(conn, &new.name, &new.address.postal_code, added_by, None).await?
    {
        return Err(already_listed(
            &new.name,
            &new.address.postal_code,
            Some(existing),
        ));
    }
    let id: i64 = sqlx::query_scalar("SELECT nextval('billers_id_seq')")
        .fetch_one(&mut *conn)
        .await?;
    let fp = fingerprint_key::active(&mut *conn, &s.keys.fingerprints).await?;
    let bank = new.bank.map(|b| seal_bank(s, &fp, id, b)).transpose()?;
    let a = &new.address;
    let inserted = sqlx::query(
        "INSERT INTO billers (id, name, category, address_line1, address_line2, city, state,
             postal_code, routing_number, account_type, number_sealed, number_masked,
             fingerprint, added_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(id)
    .bind(&new.name)
    .bind(new.category.as_str())
    .bind(&a.line1)
    .bind(&a.line2)
    .bind(&a.city)
    .bind(&a.state)
    .bind(&a.postal_code)
    .bind(bank.as_ref().map(|b| b.valid.routing_number.as_str()))
    .bind(bank.as_ref().map(|b| b.valid.account_type.as_str()))
    .bind(bank.as_ref().map(|b| b.sealed.as_slice()))
    .bind(bank.as_ref().map(|b| b.masked.as_str()))
    .bind(bank.as_ref().map(|b| b.fingerprint.as_slice()))
    .bind(added_by)
    .execute(&mut *conn)
    .await;
    match inserted {
        Ok(_) => Ok(id),
        // Added by someone else just now.
        Err(sqlx::Error::Database(ref db)) if db.is_unique_violation() => {
            Err(already_listed(&new.name, &new.address.postal_code, None))
        }
        Err(e) => Err(e.into()),
    }
}

async fn create(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<NewBiller>, JsonRejection>,
) -> Result<(StatusCode, Json<Biller>), AppError> {
    let new = body(
        payload,
        r#"a biller: {"name", "category", "address": {"line1", "city", "state", "postal_code"}}"#,
    )?;
    let me = Viewer::of(&actor)?;
    if new.bank.is_some() {
        actor.require_admin("give a biller bank details")?;
    }
    let new = new.normalized().map_err(AppError::BadRequest)?;
    let (name, paid_by) = (
        new.name.clone(),
        if new.bank.is_some() {
            PaidBy::Ach
        } else {
            PaidBy::Check
        },
    );

    let mut tx = s.db.begin().await?;
    let id = insert(&s, &mut tx, new, me.user).await?;
    audit::record(
        &mut tx,
        &actor,
        "biller.add",
        &format!("biller {id}"),
        &format!(
            "{name}, paid {}{}",
            paid_by.label(),
            if paid_by == PaidBy::Check {
                ": private until it has bank details"
            } else {
                ": shared"
            }
        ),
    )
    .await?;
    let biller = load(&mut tx, id, me).await?;
    tx.commit().await?;
    tracing::info!(id, %paid_by, "biller added");
    Ok((StatusCode::CREATED, Json(biller)))
}

// ---- PATCH /v1/billers/{id} ----

async fn change(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<BillerChange>, JsonRejection>,
) -> Result<Json<Biller>, AppError> {
    let c = body(
        payload,
        r#"a change: any of "name", "category", "address", "bank", "status""#,
    )?;
    actor.require_admin("change a biller")?;
    let name = c
        .name
        .as_deref()
        .map(biller_name)
        .transpose()
        .map_err(AppError::BadRequest)?;
    let address = c
        .address
        .map(MailingAddress::normalized)
        .transpose()
        .map_err(AppError::BadRequest)?;
    if name.is_none()
        && c.category.is_none()
        && address.is_none()
        && c.bank.is_none()
        && c.status.is_none()
    {
        return Err(AppError::BadRequest("nothing to change".into()));
    }

    let mut tx = s.db.begin().await?;
    let fp = fingerprint_key::active(&mut tx, &s.keys.fingerprints).await?;
    let bank = c.bank.map(|b| seal_bank(&s, &fp, id, b)).transpose()?;
    // Lock it: bills are checked against it (FOR SHARE) while payments are made.
    let before = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM billers WHERE id = $1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound)?
    .into_biller(true)?;

    // What it will be called and where, and whose: with bank details it's shared. A
    // clash is with the shared biller of that name, or (still private) the adder's own.
    let a = address.as_ref();
    let after_name = name.as_deref().unwrap_or(&before.name);
    let after_zip = a.map_or(before.address.postal_code.as_str(), |a| &a.postal_code);
    let after_owner = if bank.is_some() {
        None
    } else {
        before.added_by.as_deref()
    };
    let reactivated = c.status == Some(BillerStatus::Active);
    if (before.status == BillerStatus::Active || reactivated)
        && c.status != Some(BillerStatus::Retired)
        && let Some(other) = listed(&mut tx, after_name, after_zip, after_owner, Some(id)).await?
    {
        return Err(AppError::Conflict(
            if bank.is_some() && !before.is_shared() {
                format!(
                    "{after_name} at {after_zip} is already shared, as biller {other}: merge this one into it instead"
                )
            } else {
                format!(
                    "{after_name} at {after_zip} is already in the directory, as biller {other}"
                )
            },
        ));
    }
    // Its details are part of every one of its bills' (see bindings.rs).
    let bills = crate::bindings::bills_of(&mut tx, id).await?;
    let checked = crate::bindings::check_parties(&mut tx, &s.keys.binder, &bills).await?;
    let updated = sqlx::query(
        "UPDATE billers SET
             name = COALESCE($2, name),
             category = COALESCE($3, category),
             address_line1 = COALESCE($4, address_line1),
             address_line2 = COALESCE($5, address_line2),
             city = COALESCE($6, city),
             state = COALESCE($7, state),
             postal_code = COALESCE($8, postal_code),
             routing_number = COALESCE($9, routing_number),
             account_type = COALESCE($10, account_type),
             number_sealed = COALESCE($11, number_sealed),
             number_masked = COALESCE($12, number_masked),
             fingerprint = COALESCE($13, fingerprint),
             status = COALESCE($14, status),
             -- Electronic now: shared, and nobody's.
             added_by = CASE WHEN $11::bytea IS NULL THEN added_by END,
             updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(name.as_deref())
    .bind(c.category.map(BillerCategory::as_str))
    .bind(a.map(|a| a.line1.as_str()))
    .bind(a.map(|a| a.line2.as_str()))
    .bind(a.map(|a| a.city.as_str()))
    .bind(a.map(|a| a.state.as_str()))
    .bind(a.map(|a| a.postal_code.as_str()))
    .bind(bank.as_ref().map(|b| b.valid.routing_number.as_str()))
    .bind(bank.as_ref().map(|b| b.valid.account_type.as_str()))
    .bind(bank.as_ref().map(|b| b.sealed.as_slice()))
    .bind(bank.as_ref().map(|b| b.masked.as_str()))
    .bind(bank.as_ref().map(|b| b.fingerprint.as_slice()))
    .bind(c.status.map(BillerStatus::as_str))
    .execute(&mut *tx)
    .await;
    match updated {
        Ok(_) => {}
        // Added or changed by someone else just now.
        Err(sqlx::Error::Database(ref db)) if db.is_unique_violation() => {
            return Err(already_listed(after_name, after_zip, None));
        }
        Err(e) => return Err(e.into()),
    }

    // Electronic from now on: its pending check payments (no check file yet) go by ACH.
    let mut moved = 0;
    if bank.is_some() {
        let ids: Vec<i64> = sqlx::query_scalar(
            "UPDATE payment_instructions SET rail = 'ach', updated_at = now()
             WHERE status = 'pending' AND rail = 'check'
               AND creditor_account IN (SELECT account_ref FROM billing_accounts WHERE biller_id = $1)
             RETURNING id",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        moved = ids.len();
        crate::bindings::rebind_rail_change(
            &mut tx,
            &s.keys.binder,
            &ids,
            common::instructions::Rail::Check,
        )
        .await?;
    }
    checked.rebind(&mut tx, &s.keys.binder).await?;

    let mut what = Vec::new();
    if name.as_ref().is_some_and(|n| *n != before.name) {
        what.push(format!("renamed from {}", before.name));
    }
    if c.category.is_some_and(|k| k != before.category) {
        what.push("category changed".to_string());
    }
    if address.as_ref().is_some_and(|a| *a != before.address) {
        what.push("address changed".to_string());
    }
    if bank.is_some() {
        what.push(match before.paid_by {
            PaidBy::Check => format!(
                "cleared for electronic payment: paid by ACH and shared now, added by {} ({moved} pending moved)",
                before.added_by.as_deref().unwrap_or("nobody")
            ),
            PaidBy::Ach => format!("bank details replaced ({moved} pending moved)"),
        });
    }
    if let Some(st) = c.status.filter(|st| *st != before.status) {
        what.push(format!("now {st}"));
    }
    let detail = if what.is_empty() {
        "no change".to_string()
    } else {
        what.join("; ")
    };
    audit::record(
        &mut tx,
        &actor,
        "biller.change",
        &format!("biller {id}"),
        &detail,
    )
    .await?;
    let biller = load(&mut tx, id, Viewer::of(&actor)?).await?;
    tx.commit().await?;
    tracing::info!(id, %detail, "biller changed");
    Ok(Json(biller))
}

// ---- POST /v1/billers/{id}/merge ----

/// Merge private biller `id` into shared biller `into`: its bills move there (their
/// pending check payments to ACH, as `into` is paid) and it's retired.
///
/// A bill's fingerprint (the duplicate check) was taken with its old biller and can't be
/// taken again here: the customer number is sealed to the Settlement app. So the retired
/// biller remembers where it went (`merged_into`), and a bill added to `into` later is
/// checked against both fingerprints. (Two bills the same person already had, one with
/// each biller, can't be told apart: both stay.)
async fn merge(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<BillerMerge>, JsonRejection>,
) -> Result<Json<Biller>, AppError> {
    let m = body(payload, r#"{"into": the shared biller's id}"#)?;
    actor.require_admin("merge billers")?;
    if m.into == id {
        return Err(AppError::BadRequest(
            "a biller can't be merged into itself".into(),
        ));
    }
    let mut tx = s.db.begin().await?;
    // Both locked, in id order, as bills are checked against them while payments are made.
    let rows = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM billers WHERE id = ANY($1) ORDER BY id FOR UPDATE"
    )))
    .bind([id, m.into].as_slice())
    .fetch_all(&mut *tx)
    .await?;
    let mut found = rows
        .into_iter()
        .map(|r| r.into_biller(true))
        .collect::<Result<Vec<_>, _>>()?;
    let pos = |want: i64, found: &[Biller]| found.iter().position(|b| b.id == want);
    let from = pos(id, &found)
        .map(|i| found.remove(i))
        .ok_or_else(|| AppError::NotFound)?;
    let Some(into) = pos(m.into, &found).map(|i| found.remove(i)) else {
        return Err(AppError::BadRequest(format!(
            "biller {} isn't in the directory",
            m.into
        )));
    };
    if from.status != BillerStatus::Active || from.is_shared() {
        return Err(AppError::Conflict(format!(
            "biller {id} is {}: only an active private biller is merged",
            if from.is_shared() {
                "shared"
            } else {
                "retired"
            }
        )));
    }
    if into.status != BillerStatus::Active || !into.is_shared() {
        return Err(AppError::Conflict(format!(
            "biller {} isn't an active shared biller: give it bank details first",
            into.id
        )));
    }

    let moving = crate::bindings::bills_of(&mut tx, id).await?;
    let checked = crate::bindings::check_parties(&mut tx, &s.keys.binder, &moving).await?;
    let bills = sqlx::query(
        "UPDATE billing_accounts SET biller_id = $2, updated_at = now() WHERE biller_id = $1",
    )
    .bind(id)
    .bind(into.id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let moved_ids: Vec<i64> = sqlx::query_scalar(
        "UPDATE payment_instructions SET rail = 'ach', updated_at = now()
         WHERE status = 'pending' AND rail = 'check'
           AND creditor_account IN (SELECT account_ref FROM billing_accounts WHERE biller_id = $1)
         RETURNING id",
    )
    .bind(into.id)
    .fetch_all(&mut *tx)
    .await?;
    let moved = moved_ids.len();
    crate::bindings::rebind_rail_change(
        &mut tx,
        &s.keys.binder,
        &moved_ids,
        common::instructions::Rail::Check,
    )
    .await?;
    // The bills moved here are now paid as this biller's (see bindings.rs).
    checked.rebind(&mut tx, &s.keys.binder).await?;
    sqlx::query(
        "UPDATE billers SET status = 'retired', merged_into = $2, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(into.id)
    .execute(&mut *tx)
    .await?;
    let detail = format!(
        "{} (added by {}) merged into biller {} ({}): {bills} bills moved, {moved} pending moved to ACH",
        from.name,
        from.added_by.as_deref().unwrap_or("nobody"),
        into.id,
        into.name
    );
    audit::record(
        &mut tx,
        &actor,
        "biller.merge",
        &format!("biller {id}"),
        &detail,
    )
    .await?;
    let biller = load(&mut tx, into.id, Viewer::of(&actor)?).await?;
    tx.commit().await?;
    tracing::info!(id, into = into.id, bills, moved, "biller merged");
    Ok(Json(biller))
}

// ---- Development billers ----

/// Mock billers for development (`SEED_BILLERS=true`), added once to an empty
/// directory: some paid electronically (shared), some by check (private to `seed`, so
/// only admins see them), two of them card issuers. The names, addresses and bank
/// accounts are made up.
pub async fn seed(s: &AppState) -> Result<(), AppError> {
    let mut tx = s.db.begin().await?;
    // One Broker at a time, and only into an empty directory.
    sqlx::query("LOCK TABLE billers IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM billers")
        .fetch_one(&mut *tx)
        .await?;
    if count > 0 {
        return Ok(());
    }
    let address = |line1: &str, city: &str, state: &str, zip: &str| MailingAddress {
        line1: line1.into(),
        line2: String::new(),
        city: city.into(),
        state: state.into(),
        postal_code: zip.into(),
    };
    let bank = |routing: &str, number: &str| {
        Some(NewBillerBank {
            routing_number: routing.into(),
            account_number: common::sensitive::Sensitive::new(number),
            account_type: common::accounts::UsAccountType::Checking,
        })
    };
    use BillerCategory::*;
    let billers = [
        (
            "Prairie Power & Light",
            Utility,
            address("100 Grid Way", "Springfield", "IL", "62701"),
            bank("021000021", "4400100001"),
        ),
        (
            "Clearwater Utilities",
            Utility,
            address("8 Reservoir Rd", "Lakeview", "OR", "97630"),
            None,
        ),
        (
            "Summit Gas Co",
            Utility,
            address("45 Pipeline Ave", "Denver", "CO", "80202"),
            bank("011000015", "4400100002"),
        ),
        (
            "Meridian Card Services",
            CardIssuer,
            address("PO Box 2200", "Wilmington", "DE", "19801"),
            bank("021000021", "4400100003"),
        ),
        (
            "Harbor Credit Card",
            CardIssuer,
            address("PO Box 515", "Portland", "ME", "04101"),
            None,
        ),
        (
            "Beacon Mobile",
            Telecom,
            address("1 Tower Plaza", "Austin", "TX", "78701"),
            bank("011000015", "4400100004"),
        ),
        (
            "Oakridge County Treasurer",
            Government,
            address("200 Courthouse Sq", "Oakridge", "TN", "37830"),
            None,
        ),
    ];
    let n = billers.len();
    for (name, category, address, bank) in billers {
        let new = NewBiller {
            name: name.into(),
            category,
            address,
            bank,
        }
        .normalized()
        .map_err(AppError::Internal)?;
        insert(s, &mut tx, new, "seed").await?;
    }
    tx.commit().await?;
    tracing::info!(count = n, "added the development billers");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_text_takes_wildcards_literally() {
        assert_eq!(like_escaped("50%_Off\\"), "50\\%\\_off\\\\");
    }
}
