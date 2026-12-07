//! Deposit products (`common::products`):
//!
//! | Method | Path                                 | What                                          |
//! |--------|--------------------------------------|-----------------------------------------------|
//! | GET    | `/v1/deposit-products`               | The catalog, by name; `?status=` (admins)     |
//! | GET    | `/v1/deposit-products/{id}`          | One                                           |
//! | POST   | `/v1/deposit-products`               | Add one, with its first terms (admins)        |
//! | POST   | `/v1/deposit-products/{id}/versions` | New terms for it (admins)                     |
//! | PATCH  | `/v1/deposit-products/{id}`          | Retire it, or offer it again (admins)         |
//! | PUT    | `/v1/bank-accounts/{id}/product`     | Move a deposit to another version (admins)    |
//!
//! Only the components call these, always for a signed-in person. Everyone sees the
//! active products and their current terms; admins see retired ones too, every version,
//! and how many deposits not yet closed are on each.
//!
//! A version is never changed (the Broker's role can't: `database.rs`), so a deposit's
//! terms are always the ones it was opened on or moved to. A new version is for new
//! deposits; those already open stay where they are until moved. Moving is allowed to
//! any version of any active product of the same kind, older ones included.

use std::collections::HashMap;

use axum::{
    Extension, Json, Router,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
    middleware,
    routing::{get, post, put},
};
use chrono::{DateTime, Utc};
use common::{
    accounts::{Account, AccountFamily, AccountKind, UsAccountType},
    products::{
        NewProduct, NewProductVersion, Product, ProductKind, ProductMove, ProductStatus,
        ProductStatusChange, ProductTerms, ProductVersion, term_label,
    },
};
use serde::Deserialize;
use sqlx::PgConnection;

use crate::{
    AppState, accounts, audit,
    auth::{self, Actor, Scope},
    error::AppError,
};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/deposit-products", get(list).post(create))
        .route("/v1/deposit-products/{id}", get(fetch).patch(change_status))
        .route("/v1/deposit-products/{id}/versions", post(add_version))
        .route("/v1/bank-accounts/{id}/product", put(move_account))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

#[derive(sqlx::FromRow)]
struct ProductRow {
    id: i64,
    name: String,
    kind: String,
    status: String,
    created_by: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct VersionRow {
    id: i64,
    product_id: i64,
    version: i32,
    apy_bps: i32,
    monthly_fee_minor: i64,
    fee_waiver_balance_minor: Option<i64>,
    min_opening_minor: i64,
    overdraft_limit_minor: i64,
    monthly_withdrawal_limit: Option<i32>,
    term_months: Option<i32>,
    penalty_days: Option<i32>,
    created_by: String,
    created_at: DateTime<Utc>,
    open_accounts: i64,
}

impl VersionRow {
    fn terms(&self) -> ProductTerms {
        ProductTerms {
            apy_bps: self.apy_bps,
            monthly_fee_minor: self.monthly_fee_minor,
            fee_waiver_balance_minor: self.fee_waiver_balance_minor,
            min_opening_minor: self.min_opening_minor,
            overdraft_limit_minor: self.overdraft_limit_minor,
            monthly_withdrawal_limit: self.monthly_withdrawal_limit,
            term_months: self.term_months,
            penalty_days: self.penalty_days,
        }
    }

    fn into_version(self, admin: bool) -> ProductVersion {
        ProductVersion {
            terms: self.terms(),
            id: self.id,
            product_id: self.product_id,
            version: self.version,
            created_by: self.created_by,
            created_at: self.created_at,
            open_accounts: admin.then_some(self.open_accounts),
        }
    }
}

const VERSION_COLUMNS: &str = "v.id, v.product_id, v.version, v.apy_bps, v.monthly_fee_minor, \
    v.fee_waiver_balance_minor, v.min_opening_minor, v.overdraft_limit_minor, \
    v.monthly_withdrawal_limit, v.term_months, v.penalty_days, v.created_by, v.created_at, \
    (SELECT count(*) FROM bank_accounts a \
     WHERE a.product_version_id = v.id AND a.status <> 'closed') AS open_accounts";

/// Products (all, or the one `id`) with the statuses in `statuses`, by name, each with its
/// current version; for admins, every version too (newest first) with its deposits.
async fn load(
    conn: &mut PgConnection,
    id: Option<i64>,
    statuses: &[&str],
    admin: bool,
) -> Result<Vec<Product>, AppError> {
    let rows: Vec<ProductRow> = sqlx::query_as(
        "SELECT id, name, kind, status, created_by, created_at, updated_at
         FROM deposit_products
         WHERE ($1::bigint IS NULL OR id = $1) AND status = ANY($2)
         ORDER BY name",
    )
    .bind(id)
    .bind(statuses)
    .fetch_all(&mut *conn)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let versions: Vec<VersionRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {VERSION_COLUMNS} FROM deposit_product_versions v
         WHERE v.product_id = ANY($1)
         ORDER BY v.product_id, v.version DESC"
    )))
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    let mut by_product: HashMap<i64, Vec<ProductVersion>> = HashMap::new();
    for v in versions {
        by_product
            .entry(v.product_id)
            .or_default()
            .push(v.into_version(admin));
    }
    rows.into_iter()
        .map(|r| {
            let versions = by_product.remove(&r.id).unwrap_or_default();
            let current = versions.first().cloned().ok_or_else(|| {
                AppError::Internal(format!("deposit product {} has no versions", r.id))
            })?;
            Ok(Product {
                id: r.id,
                name: r.name,
                kind: r.kind.parse().map_err(AppError::Internal)?,
                status: r.status.parse().map_err(AppError::Internal)?,
                created_by: r.created_by,
                created_at: r.created_at,
                updated_at: r.updated_at,
                current,
                versions: if admin { versions } else { Vec::new() },
            })
        })
        .collect()
}

/// One product: 404 if it doesn't exist, or (for a user) if it's retired.
async fn load_one(conn: &mut PgConnection, id: i64, admin: bool) -> Result<Product, AppError> {
    let statuses: &[&str] = if admin {
        &["active", "retired"]
    } else {
        &["active"]
    };
    load(conn, Some(id), statuses, admin)
        .await?
        .pop()
        .ok_or(AppError::NotFound)
}

fn body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, AppError> {
    payload
        .map(|Json(v)| v)
        .map_err(|e| AppError::BadRequest(e.body_text()))
}

// ---- Reading ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    status: Option<ProductStatus>,
}

async fn list(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Vec<Product>>, AppError> {
    actor.scope()?;
    let Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let admin = actor.is_admin();
    let statuses: Vec<&str> = match (p.status, admin) {
        (Some(s), true) => vec![s.as_str()],
        (None, true) => vec!["active", "retired"],
        // Users see only what's offered.
        (Some(ProductStatus::Retired), false) => Vec::new(),
        (_, false) => vec!["active"],
    };
    let mut conn = s.db.acquire().await?;
    Ok(Json(load(&mut conn, None, &statuses, admin).await?))
}

async fn fetch(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<Product>, AppError> {
    actor.scope()?;
    let mut conn = s.db.acquire().await?;
    Ok(Json(load_one(&mut conn, id, actor.is_admin()).await?))
}

// ---- Changing the catalog ----

async fn insert_version(
    conn: &mut PgConnection,
    actor: &Actor,
    product_id: i64,
    version: i32,
    t: &ProductTerms,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO deposit_product_versions (product_id, version, apy_bps,
             monthly_fee_minor, fee_waiver_balance_minor, min_opening_minor,
             overdraft_limit_minor, monthly_withdrawal_limit, term_months, penalty_days,
             created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(product_id)
    .bind(version)
    .bind(t.apy_bps)
    .bind(t.monthly_fee_minor)
    .bind(t.fee_waiver_balance_minor)
    .bind(t.min_opening_minor)
    .bind(t.overdraft_limit_minor)
    .bind(t.monthly_withdrawal_limit)
    .bind(t.term_months)
    .bind(t.penalty_days)
    .bind(actor.user()?)
    .execute(conn)
    .await?;
    Ok(())
}

/// What the audit log says about a version's terms (none of them secret).
fn describe(t: &ProductTerms) -> String {
    let usd = |m: i64| common::money::format_amount(m, "USD");
    if let Some(term) = t.term_months {
        return format!(
            "{} term, APY {}.{:02}%, minimum opening {}, early-close penalty {} days' interest",
            term_label(term),
            t.apy_bps / 100,
            t.apy_bps % 100,
            usd(t.min_opening_minor),
            t.penalty_days.unwrap_or(0)
        );
    }
    let mut parts = vec![
        format!("APY {}.{:02}%", t.apy_bps / 100, t.apy_bps % 100),
        format!("fee {}", usd(t.monthly_fee_minor)),
    ];
    if let Some(w) = t.fee_waiver_balance_minor {
        parts.push(format!("waived from {}", usd(w)));
    }
    parts.push(format!("minimum opening {}", usd(t.min_opening_minor)));
    parts.push(format!("overdraft {}", usd(t.overdraft_limit_minor)));
    parts.push(match t.monthly_withdrawal_limit {
        Some(n) => format!("{n} withdrawals a month"),
        None => "unlimited withdrawals".into(),
    });
    parts.join(", ")
}

/// `POST /v1/deposit-products`: a product and its version 1.
async fn create(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<NewProduct>, JsonRejection>,
) -> Result<(StatusCode, Json<Product>), AppError> {
    actor.require_admin("add deposit products")?;
    let new = body(payload)?;
    let name = new.validate().map_err(AppError::BadRequest)?;

    let mut tx = s.db.begin().await?;
    let id: Result<i64, _> = sqlx::query_scalar(
        "INSERT INTO deposit_products (name, kind, created_by) VALUES ($1, $2, $3)
         RETURNING id",
    )
    .bind(&name)
    .bind(new.kind.as_str())
    .bind(actor.user()?)
    .fetch_one(&mut *tx)
    .await;
    let id = match id {
        Ok(id) => id,
        Err(sqlx::Error::Database(ref db)) if db.is_unique_violation() => {
            return Err(AppError::Conflict(format!(
                "there's already a product named {name:?}"
            )));
        }
        Err(e) => return Err(e.into()),
    };
    insert_version(&mut tx, &actor, id, 1, &new.terms).await?;
    audit::record(
        &mut tx,
        &actor,
        "product.add",
        &format!("product {id}"),
        &format!("{name} ({}), v1: {}", new.kind, describe(&new.terms)),
    )
    .await?;
    let product = load_one(&mut tx, id, true).await?;
    tx.commit().await?;
    tracing::info!(id, name = %product.name, "deposit product added");
    Ok((StatusCode::CREATED, Json(product)))
}

/// The product, locked until the commit (`FOR UPDATE`): 404 if there's none.
async fn lock_product(conn: &mut PgConnection, id: i64) -> Result<ProductRow, AppError> {
    sqlx::query_as(
        "SELECT id, name, kind, status, created_by, created_at, updated_at
         FROM deposit_products WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?
    .ok_or(AppError::NotFound)
}

/// `POST /v1/deposit-products/{id}/versions`: new terms, for deposits opened from now on.
async fn add_version(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<NewProductVersion>, JsonRejection>,
) -> Result<(StatusCode, Json<Product>), AppError> {
    actor.require_admin("change deposit products")?;
    let new = body(payload)?;

    let mut tx = s.db.begin().await?;
    // Locked, so two new versions can't both be numbered the same, and a deposit being
    // opened (which holds it FOR SHARE) gets the version that was current when it began.
    let product = lock_product(&mut tx, id).await?;
    let kind: ProductKind = product.kind.parse().map_err(AppError::Internal)?;
    if product.status == ProductStatus::Retired.as_str() {
        return Err(AppError::Conflict(format!(
            "{} is retired: offer it again before changing its terms",
            product.name
        )));
    }
    new.terms.validate(kind).map_err(AppError::BadRequest)?;
    let current = load_one(&mut tx, id, true).await?.current;
    if current.terms == new.terms {
        return Err(AppError::Conflict(format!(
            "those are already the terms of {} v{}",
            product.name, current.version
        )));
    }
    let version = current.version + 1;
    insert_version(&mut tx, &actor, id, version, &new.terms).await?;
    audit::record(
        &mut tx,
        &actor,
        "product.version",
        &format!("product {id}"),
        &format!("{} v{version}: {}", product.name, describe(&new.terms)),
    )
    .await?;
    let product = load_one(&mut tx, id, true).await?;
    tx.commit().await?;
    tracing::info!(id, version, "deposit product version added");
    Ok((StatusCode::CREATED, Json(product)))
}

/// `PATCH /v1/deposit-products/{id}`: retire it (deposits on it keep it), or offer it
/// again.
async fn change_status(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<ProductStatusChange>, JsonRejection>,
) -> Result<Json<Product>, AppError> {
    actor.require_admin("retire or offer deposit products")?;
    let change = body(payload)?;
    let next = change.status;

    let mut tx = s.db.begin().await?;
    let product = lock_product(&mut tx, id).await?;
    if product.status == next.as_str() {
        return Err(AppError::Conflict(format!(
            "{} is already {next}",
            product.name
        )));
    }
    sqlx::query("UPDATE deposit_products SET status = $1, updated_at = now() WHERE id = $2")
        .bind(next.as_str())
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut tx,
        &actor,
        "product.status",
        &format!("product {id}"),
        &format!("{} now {next}", product.name),
    )
    .await?;
    let product = load_one(&mut tx, id, true).await?;
    tx.commit().await?;
    tracing::info!(id, status = %next, "deposit product status changed");
    Ok(Json(product))
}

// ---- Deposits and their products ----

/// The product a new deposit goes on, and its version then.
pub struct ForNewDeposit {
    pub name: String,
    pub kind: ProductKind,
    pub version_id: i64,
    pub min_opening_minor: i64,
}

/// What a new deposit is opened on: product `product_id`, or else the oldest active
/// product of `account_type` (the Bank's default for that type). It must be active, and
/// of `account_type` when both are given. The product stays locked (`FOR SHARE`) until
/// the caller commits, so it can't be retired or get new terms meanwhile.
pub async fn for_new_deposit(
    conn: &mut PgConnection,
    product_id: Option<i64>,
    account_type: Option<UsAccountType>,
) -> Result<ForNewDeposit, AppError> {
    let row: Option<(i64, String, String, String)> = match product_id {
        Some(id) => {
            sqlx::query_as(
                "SELECT id, name, kind, status FROM deposit_products WHERE id = $1 FOR SHARE",
            )
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?
        }
        None => {
            let kind = account_type.ok_or_else(|| {
                AppError::BadRequest("a deposit needs a product_id (or an account_type)".into())
            })?;
            sqlx::query_as(
                "SELECT id, name, kind, status FROM deposit_products
                 WHERE kind = $1 AND status = 'active'
                 ORDER BY id LIMIT 1 FOR SHARE",
            )
            .bind(kind.as_str())
            .fetch_optional(&mut *conn)
            .await?
        }
    };
    let Some((id, name, kind, status)) = row else {
        return Err(match (product_id, account_type) {
            (Some(id), _) => AppError::BadRequest(format!("deposit product {id} doesn't exist")),
            (None, Some(t)) => AppError::Conflict(format!(
                "no {t} product is offered: an admin must add one first"
            )),
            (None, None) => AppError::Internal("no product asked for".into()),
        });
    };
    let kind: ProductKind = kind.parse().map_err(AppError::Internal)?;
    if status != ProductStatus::Active.as_str() {
        return Err(AppError::Conflict(format!(
            "{name} is retired: it isn't offered for new deposits"
        )));
    }
    if let Some(t) = account_type
        && t != kind.account_type()
    {
        return Err(AppError::BadRequest(format!(
            "{name} is a {kind} product, not {t}"
        )));
    }
    let (version_id, min_opening_minor): (i64, i64) = sqlx::query_as(
        "SELECT id, min_opening_minor FROM deposit_product_versions WHERE product_id = $1
         ORDER BY version DESC LIMIT 1",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(ForNewDeposit {
        name,
        kind,
        version_id,
        min_opening_minor,
    })
}

/// Version `version_id`'s minimum opening deposit.
pub async fn min_opening(conn: &mut PgConnection, version_id: i64) -> Result<i64, AppError> {
    Ok(
        sqlx::query_scalar("SELECT min_opening_minor FROM deposit_product_versions WHERE id = $1")
            .bind(version_id)
            .fetch_one(conn)
            .await?,
    )
}

/// A deposit pending funding becomes active once what's posted to it reaches its
/// version's minimum opening deposit: called whenever money is posted to one of the
/// Bank's accounts (`ledger::post_lines`), and when a deposit moves version.
pub async fn activate_if_funded(
    conn: &mut PgConnection,
    account_ref: &str,
) -> Result<(), AppError> {
    let min: Option<i64> = sqlx::query_scalar(
        "UPDATE bank_accounts a SET status = 'active', updated_at = now()
         FROM deposit_product_versions v
         WHERE a.account_ref = $1 AND a.status = 'pending_funding'
           AND v.id = a.product_version_id
           AND ledger_posted(a.account_ref) >= v.min_opening_minor
         RETURNING v.min_opening_minor",
    )
    .bind(account_ref)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(min) = min {
        audit::record(
            conn,
            &Actor::service(auth::Caller::Settlement, "broker"),
            "account.status",
            &format!("account {account_ref}"),
            &format!(
                "now active: its opening deposit (at least {} USD) arrived",
                common::money::format_amount(min, "USD")
            ),
        )
        .await?;
        tracing::info!(account_ref, "deposit funded: now active");
    }
    Ok(())
}

/// Instructions counted against a withdrawal limit when a payment is made or changed:
/// every one not cancelled or failed.
pub const PLANNED: &[&str] = &["pending", "submitted", "completed"];
/// ...and when one is sent: those already sent.
pub const SENT: &[&str] = &["submitted", "completed"];

/// Why `account` can't make another payment out dated `date`, if its product limits how
/// many it may make a month and that many (in `statuses`, other than `except`, plus
/// `also`) are already dated that month. None for an account with no limit.
pub async fn over_withdrawal_limit(
    conn: &mut PgConnection,
    account: &str,
    date: chrono::NaiveDate,
    except: Option<i64>,
    statuses: &[&str],
    also: i64,
) -> Result<Option<String>, AppError> {
    use chrono::{Datelike, Months};
    if !account.starts_with("ACC-") {
        return Ok(None);
    }
    let limit: Option<Option<i32>> = sqlx::query_scalar(
        "SELECT v.monthly_withdrawal_limit FROM bank_accounts a
         JOIN deposit_product_versions v ON v.id = a.product_version_id
         WHERE a.account_ref = $1",
    )
    .bind(account)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(Some(limit)) = limit else {
        return Ok(None);
    };
    let first = date.with_day(1).unwrap_or(date);
    let next = first + Months::new(1);
    let used: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM payment_instructions
         WHERE debtor_account = $1 AND status = ANY($2)
           AND payment_date >= $3 AND payment_date < $4
           AND ($5::bigint IS NULL OR id <> $5)",
    )
    .bind(account)
    .bind(statuses)
    .bind(first)
    .bind(next)
    .bind(except)
    .fetch_one(&mut *conn)
    .await?;
    let used = used + also;
    if used < i64::from(limit) {
        return Ok(None);
    }
    Ok(Some(format!(
        "{account} may make {limit} payment{} out a month on its product, and {} already \
         {} dated {}",
        if limit == 1 { "" } else { "s" },
        used,
        if used == 1 { "is" } else { "are" },
        first.format("%B %Y")
    )))
}

#[derive(sqlx::FromRow)]
struct MovingDeposit {
    account_ref: String,
    kind: String,
    status: String,
    account_type: Option<String>,
    product_version_id: Option<i64>,
}

/// `PUT /v1/bank-accounts/{id}/product`: move a deposit to another version, of its own
/// product or another active one of the same kind. Its terms change from now on; nothing
/// already posted or held changes.
async fn move_account(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<ProductMove>, JsonRejection>,
) -> Result<Json<Account>, AppError> {
    actor.require_admin("move deposits to another product")?;
    let ProductMove { version_id } = body(payload)?;

    let mut tx = s.db.begin().await?;
    let account: Option<MovingDeposit> = sqlx::query_as(
        "SELECT account_ref, kind, status, account_type, product_version_id
         FROM bank_accounts WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(MovingDeposit {
        account_ref,
        kind,
        status,
        account_type,
        product_version_id: from_version,
    }) = account
    else {
        return Err(AppError::NotFound);
    };
    if kind != AccountKind::Deposit.as_str() {
        return Err(AppError::BadRequest(format!(
            "{account_ref} isn't a deposit: only deposits have products"
        )));
    }
    if status == "closed" {
        return Err(AppError::Conflict(format!("{account_ref} is closed")));
    }
    if from_version == Some(version_id) {
        return Err(AppError::Conflict(format!(
            "{account_ref} is already on that version"
        )));
    }
    let target: Option<(String, String, String, i32)> = sqlx::query_as(
        "SELECT p.name, p.kind, p.status, v.version
         FROM deposit_product_versions v JOIN deposit_products p ON p.id = v.product_id
         WHERE v.id = $1
         FOR SHARE OF p",
    )
    .bind(version_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((name, product_kind, product_status, version)) = target else {
        return Err(AppError::BadRequest(format!(
            "deposit product version {version_id} doesn't exist"
        )));
    };
    let before = accounts::load(&mut tx, AccountFamily::Bank, id, &Scope::All).await?;
    let from_kind = before.product.as_ref().map(|p| p.kind);
    // A certificate keeps the terms it began its term on until it matures.
    if from_kind == Some(ProductKind::Certificate) {
        return Err(AppError::Conflict(format!(
            "{account_ref} is a certificate of deposit: it keeps its terms until it matures"
        )));
    }
    let same_kind = match from_kind {
        Some(k) => k.as_str() == product_kind,
        None => account_type.as_deref() == Some(product_kind.as_str()),
    };
    if !same_kind {
        return Err(AppError::BadRequest(format!(
            "{account_ref} is a {} account: {name} is a {product_kind} product",
            from_kind.map_or_else(
                || account_type.as_deref().unwrap_or("deposit").to_string(),
                |k| k.as_str().to_string()
            )
        )));
    }
    if product_status != ProductStatus::Active.as_str() {
        return Err(AppError::Conflict(format!(
            "{name} is retired: deposits can't move to it"
        )));
    }
    sqlx::query(
        "UPDATE bank_accounts SET product_version_id = $1, updated_at = now() WHERE id = $2",
    )
    .bind(version_id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    // A lower minimum may be one it already has.
    activate_if_funded(&mut tx, &account_ref).await?;
    let from = before
        .product
        .map(|p| format!("{} v{}", p.name, p.version))
        .unwrap_or_else(|| "no product".into());
    audit::record(
        &mut tx,
        &actor,
        "account.product",
        &format!("account {account_ref}"),
        &format!("from {from} to {name} v{version}"),
    )
    .await?;
    let account = accounts::load(&mut tx, AccountFamily::Bank, id, &Scope::All).await?;
    tx.commit().await?;
    tracing::info!(id, account_ref = %account_ref, version_id, "deposit moved to another product version");
    Ok(Json(account))
}
