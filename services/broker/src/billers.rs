//! The biller directory (`common::billers`):
//!
//! | Method | Path               | What                                                       |
//! |--------|--------------------|------------------------------------------------------------|
//! | GET    | `/v1/billers?q=`   | Up to 20 billers whose name contains `q` (2+ characters)   |
//! | GET    | `/v1/billers`      | Every biller, by name; `?status=` (admins)                 |
//! | GET    | `/v1/billers/{id}` | One                                                        |
//! | POST   | `/v1/billers`      | Add one: anyone, paid by check; with `bank`, admins only   |
//! | PATCH  | `/v1/billers/{id}` | Correct it, add bank details, retire it (admins)           |
//!
//! Only the components call these, always for a signed-in person. Everyone sees active
//! billers' names, categories, addresses and how they're paid; only admins see retired
//! ones, who added each, and its bank details (the number masked: the Broker can't open
//! it, it's sealed to the Settlement app's key under `biller:<id>`).
//!
//! When an admin gives a biller bank details, its bills are paid by ACH from then on:
//! its pending check payments, not yet in a check file, move to ACH in the same
//! transaction.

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
    Biller, BillerBank, BillerCategory, BillerChange, BillerStatus, MAX_RESULTS, MIN_QUERY_LEN,
    MailingAddress, NewBiller, NewBillerBank, PaidBy, ValidBillerBank, biller_name,
};
use serde::Deserialize;
use sqlx::PgConnection;

use crate::{
    AppState, audit,
    auth::{self, Actor},
    error::AppError,
};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/billers", get(list).post(create))
        .route("/v1/billers/{id}", get(fetch).patch(change))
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
    added_by: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

const COLUMNS: &str = "id, name, category, address_line1, address_line2, city, state, \
    postal_code, routing_number, account_type, number_masked, status, added_by, created_at, \
    updated_at";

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
            added_by: admin.then_some(self.added_by),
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
    actor.user()?;
    let admin = actor.is_admin();
    // Users see active billers only.
    let status = match (admin, p.status) {
        (true, s) => s,
        (false, None | Some(BillerStatus::Active)) => Some(BillerStatus::Active),
        (false, Some(_)) => {
            return Err(AppError::Forbidden(
                "only admins may list retired billers".into(),
            ));
        }
    };
    let rows = match p.q.as_deref().map(str::trim) {
        Some(q) => {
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
            let like = like_escaped(q);
            // Names that start with it first, then the others, each by name.
            sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
                "SELECT {COLUMNS} FROM billers
                 WHERE lower(name) LIKE '%' || $1 || '%' ESCAPE '\\'
                   AND ($2::text IS NULL OR status = $2)
                 ORDER BY lower(name) LIKE $1 || '%' ESCAPE '\\' DESC, lower(name), id
                 LIMIT $3"
            )))
            .bind(&like)
            .bind(status.map(|s| s.as_str()))
            .bind(MAX_RESULTS)
            .fetch_all(&s.db)
            .await?
        }
        None => {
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
        }
    };
    let billers = rows
        .into_iter()
        .map(|r| r.into_biller(admin))
        .collect::<Result<_, _>>()?;
    Ok(Json(billers))
}

// ---- GET /v1/billers/{id} ----

/// One biller (in the caller's transaction, if any). A retired one is, to a user, as
/// missing as one that doesn't exist.
async fn load(conn: &mut PgConnection, id: i64, admin: bool) -> Result<Biller, AppError> {
    sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM billers WHERE id = $1 AND ($2 OR status = 'active')"
    )))
    .bind(id)
    .bind(admin)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::NotFound)?
    .into_biller(admin)
}

async fn fetch(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<Biller>, AppError> {
    actor.user()?;
    let mut conn = s.db.acquire().await?;
    Ok(Json(load(&mut conn, id, actor.is_admin()).await?))
}

// ---- POST /v1/billers ----

/// Bank details, checked, sealed and fingerprinted, ready to store for biller `id`.
struct SealedBank {
    valid: ValidBillerBank,
    sealed: Vec<u8>,
    masked: String,
    fingerprint: Vec<u8>,
}

fn seal_bank(s: &AppState, id: i64, bank: NewBillerBank) -> Result<SealedBank, AppError> {
    let valid = bank.validate(&s.bank).map_err(AppError::BadRequest)?;
    let sealed = s
        .keys
        .sealing
        .seal(&format!("biller:{id}"), &valid.number)
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(SealedBank {
        masked: valid.number.masked(),
        fingerprint: s.keys.fingerprints.fingerprint(&valid.identity),
        sealed,
        valid,
    })
}

/// 409 for an active biller with this name and ZIP code (there's at most one).
fn already_listed(name: &str, postal_code: &str, id: Option<i64>) -> AppError {
    AppError::Conflict(match id {
        Some(id) => format!("{name} at {postal_code} is already in the directory, as biller {id}"),
        None => format!("{name} at {postal_code} is already in the directory"),
    })
}

/// The active biller with this name and ZIP code, if there is one.
async fn listed(
    conn: &mut PgConnection,
    name: &str,
    postal_code: &str,
) -> Result<Option<i64>, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM billers
         WHERE lower(name) = lower($1) AND postal_code = $2 AND status = 'active'",
    )
    .bind(name)
    .bind(postal_code)
    .fetch_optional(conn)
    .await?)
}

/// Insert a biller (bank details optional) as `added_by`, returning its id.
async fn insert(
    s: &AppState,
    conn: &mut PgConnection,
    new: NewBiller,
    added_by: &str,
) -> Result<i64, AppError> {
    if let Some(existing) = listed(conn, &new.name, &new.address.postal_code).await? {
        return Err(already_listed(
            &new.name,
            &new.address.postal_code,
            Some(existing),
        ));
    }
    let id: i64 = sqlx::query_scalar("SELECT nextval('billers_id_seq')")
        .fetch_one(&mut *conn)
        .await?;
    let bank = new.bank.map(|b| seal_bank(s, id, b)).transpose()?;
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
    let user = actor.user()?.to_string();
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
    let id = insert(&s, &mut tx, new, &user).await?;
    audit::record(
        &mut tx,
        &actor,
        "biller.add",
        &format!("biller {id}"),
        &format!("{name}, paid {}", paid_by.label()),
    )
    .await?;
    let biller = load(&mut tx, id, actor.is_admin()).await?;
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
    let bank = c.bank.map(|b| seal_bank(&s, id, b)).transpose()?;
    if name.is_none()
        && c.category.is_none()
        && address.is_none()
        && bank.is_none()
        && c.status.is_none()
    {
        return Err(AppError::BadRequest("nothing to change".into()));
    }

    let mut tx = s.db.begin().await?;
    // Lock it: bills are checked against it (FOR SHARE) while payments are made.
    let before = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM billers WHERE id = $1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound)?
    .into_biller(true)?;

    let a = address.as_ref();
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
        Err(sqlx::Error::Database(ref db)) if db.is_unique_violation() => {
            let n = name.as_deref().unwrap_or(&before.name);
            let zip = a.map_or(before.address.postal_code.as_str(), |a| &a.postal_code);
            return Err(already_listed(n, zip, None));
        }
        Err(e) => return Err(e.into()),
    }

    // Electronic from now on: its pending check payments (no check file yet) go by ACH.
    let mut moved = 0;
    if bank.is_some() {
        moved = sqlx::query(
            "UPDATE payment_instructions SET rail = 'ach', updated_at = now()
             WHERE status = 'pending' AND rail = 'check'
               AND creditor_account IN (SELECT account_ref FROM billing_accounts WHERE biller_id = $1)",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }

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
            PaidBy::Check => format!("bank details added: paid by ACH now ({moved} pending moved)"),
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
    let biller = load(&mut tx, id, true).await?;
    tx.commit().await?;
    tracing::info!(id, %detail, "biller changed");
    Ok(Json(biller))
}

// ---- Development billers ----

/// Mock billers for development (`SEED_BILLERS=true`), added once to an empty
/// directory: some paid electronically, some by check, two of them card issuers. The
/// names, addresses and bank accounts are made up.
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
