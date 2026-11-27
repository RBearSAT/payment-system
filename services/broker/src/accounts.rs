//! Account endpoints:
//!
//! | Method | Path             | What                                                   |
//! |--------|------------------|--------------------------------------------------------|
//! | POST   | `/accounts`      | Open one (starts `active`); 409 if it's already open   |
//! | GET    | `/accounts`      | List, newest first; `?status=&limit=`                  |
//! | GET    | `/accounts/{id}` | Fetch one                                              |
//! | PATCH  | `/accounts/{id}` | Change status: `{"status": "frozen"}` etc.             |
//!
//! Only the web apps may use these (`APP_TOKEN`; see `auth.rs`).
//!
//! There's deliberately no DELETE: accounts are closed, never removed.
//!
//! Opening an account is the only time a full number reaches the Broker. It's
//! validated, sealed to the Settlement app's public key (the Broker can't open it
//! again), masked, and fingerprinted to spot duplicates. Responses, logs and error
//! messages only ever contain the account reference and the masked number.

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
use common::accounts::{Account, AccountDetails, AccountStatus, AccountStatusChange, NewAccount};
use serde::Deserialize;

use sqlx::AssertSqlSafe;

use crate::{
    AppState, audit,
    auth::{self, Actor},
    error::AppError,
};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

/// The columns of `accounts` that may leave the Broker: everything except the sealed
/// number and the fingerprint. The only text ever spliced into SQL (hence
/// `AssertSqlSafe` where it's used): a constant, never input; values are always bound.
pub const PUBLIC_COLUMNS: &str = "id, account_ref, name, currency, status, kind, \
    routing_number, account_type, sort_code, bic, country, card_brand, card_exp_month, \
    card_exp_year, number_masked, created_at, updated_at";

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/accounts", get(list).post(create))
        .route("/accounts/{id}", get(fetch).patch(change_status))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

/// A row as stored (without the sealed number): enums are TEXT, parsed by `into_account`.
#[derive(sqlx::FromRow)]
pub struct Row {
    pub id: i64,
    pub account_ref: String,
    pub name: String,
    pub currency: String,
    pub status: String,
    pub kind: String,
    pub routing_number: Option<String>,
    pub account_type: Option<String>,
    pub sort_code: Option<String>,
    pub bic: Option<String>,
    pub country: Option<String>,
    pub card_brand: Option<String>,
    pub card_exp_month: Option<i16>,
    pub card_exp_year: Option<i16>,
    pub number_masked: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Parse an optional stored TEXT value into its enum.
fn parse_opt<T: std::str::FromStr<Err = String>>(v: Option<String>) -> Result<Option<T>, AppError> {
    v.map(|s| s.parse().map_err(AppError::Internal)).transpose()
}

impl Row {
    pub fn into_account(self) -> Result<Account, AppError> {
        let bad = || AppError::Internal("bad card expiry".into());
        let month = self
            .card_exp_month
            .map(|n| u8::try_from(n).map_err(|_| bad()))
            .transpose()?;
        let year = self
            .card_exp_year
            .map(|n| u16::try_from(n).map_err(|_| bad()))
            .transpose()?;
        Ok(Account {
            id: self.id,
            account_ref: self.account_ref,
            name: self.name,
            currency: self.currency,
            status: self.status.parse().map_err(AppError::Internal)?,
            kind: self.kind.parse().map_err(AppError::Internal)?,
            details: AccountDetails {
                routing_number: self.routing_number,
                account_type: parse_opt(self.account_type)?,
                sort_code: self.sort_code,
                bic: self.bic,
                country: self.country,
                card_brand: parse_opt(self.card_brand)?,
                card_exp_month: month,
                card_exp_year: year,
                number_masked: self.number_masked,
            },
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

async fn create(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<NewAccount>, JsonRejection>,
) -> Result<(StatusCode, Json<Account>), AppError> {
    actor.user()?;
    // Not `e.body_text()`: a JSON type error can quote the value it choked on, which
    // could be a card number sent as a JSON number.
    let Json(new) = payload.map_err(|_| {
        AppError::BadRequest(
            "the body must be an account: {\"name\", \"currency\", \"details\": {\"kind\", …}}"
                .into(),
        )
    })?;
    let valid = new
        .validate(Utc::now().date_naive())
        .map_err(AppError::BadRequest)?;
    let fingerprint = s.keys.fingerprints.fingerprint(&valid.identity);

    let mut tx = s.db.begin().await?;
    // The reference comes first: the sealed number is bound to it.
    let n: i64 = sqlx::query_scalar("SELECT nextval('account_ref_seq')")
        .fetch_one(&mut *tx)
        .await?;
    let account_ref = format!("ACC-{n:08}");
    let sealed = s
        .keys
        .sealing
        .seal(&account_ref, &valid.number)
        .map_err(|e| AppError::Internal(e.to_string()))?;

    let d = &valid.details;
    // Validation keeps the year within 2000–2100; checked anyway rather than wrapped.
    let card_exp_year = d
        .card_exp_year
        .map(i16::try_from)
        .transpose()
        .map_err(|_| AppError::BadRequest("card expiry year is out of range".into()))?;
    let row = sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "INSERT INTO accounts (account_ref, name, currency, kind, routing_number, account_type,
             sort_code, bic, country, card_brand, card_exp_month, card_exp_year,
             number_sealed, number_masked, fingerprint)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         RETURNING {PUBLIC_COLUMNS}"
    )))
    .bind(&account_ref)
    .bind(&valid.name)
    .bind(&valid.currency)
    .bind(valid.kind.as_str())
    .bind(&d.routing_number)
    .bind(d.account_type.map(|t| t.as_str()))
    .bind(&d.sort_code)
    .bind(&d.bic)
    .bind(&d.country)
    .bind(d.card_brand.map(|b| b.as_str()))
    .bind(d.card_exp_month.map(i16::from))
    .bind(card_exp_year)
    .bind(&sealed)
    .bind(&d.number_masked)
    .bind(&fingerprint)
    .fetch_one(&mut *tx)
    .await;

    let row = match row {
        Ok(row) => row,
        Err(sqlx::Error::Database(ref db)) if db.is_unique_violation() => {
            // Same fingerprint as an open account: say which one, never the number.
            drop(tx);
            let existing: Option<String> = sqlx::query_scalar(
                "SELECT account_ref FROM accounts WHERE fingerprint = $1 AND status <> 'closed'",
            )
            .bind(&fingerprint)
            .fetch_optional(&s.db)
            .await?;
            let what = match valid.kind {
                common::accounts::AccountKind::Card => "this card",
                _ => "this bank account",
            };
            return Err(AppError::Conflict(match existing {
                Some(r) => format!("{what} is already open as {r}"),
                None => format!("{what} is already open"),
            }));
        }
        Err(e) => return Err(e.into()),
    };
    audit::record(
        &mut tx,
        &actor,
        "account.open",
        &format!("account {account_ref}"),
        &format!("{} account in {}", valid.kind, valid.currency),
    )
    .await?;
    tx.commit().await?;

    let account = row.into_account()?;
    tracing::info!(
        id = account.id,
        account_ref = %account.account_ref,
        kind = %account.kind,
        "account opened"
    );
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
    let rows = sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "SELECT {PUBLIC_COLUMNS} FROM accounts
         WHERE ($1::text IS NULL OR status = $1)
         ORDER BY id DESC
         LIMIT $2"
    )))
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
    let row = sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "SELECT {PUBLIC_COLUMNS} FROM accounts WHERE id = $1"
    )))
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
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<AccountStatusChange>, JsonRejection>,
) -> Result<Json<Account>, AppError> {
    let Json(change) = payload.map_err(|e| AppError::BadRequest(e.body_text()))?;
    actor.user()?;
    let next = change.status;
    let from: Vec<&str> = AccountStatus::allowed_from(next)
        .into_iter()
        .map(AccountStatus::as_str)
        .collect();

    let mut tx = s.db.begin().await?;
    let updated = sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "UPDATE accounts SET status = $1, updated_at = now()
         WHERE id = $2 AND status = ANY($3)
         RETURNING {PUBLIC_COLUMNS}"
    )))
    .bind(next.as_str())
    .bind(id)
    .bind(&from)
    .fetch_optional(&mut *tx)
    .await?;
    // (No duplicate check needed: frozen accounts still count as open, so no status
    // change can make two open accounts share a fingerprint.)

    match updated {
        Some(row) => {
            let account = row.into_account()?;
            audit::record(
                &mut tx,
                &actor,
                "account.status",
                &format!("account {}", account.account_ref),
                &format!("now {next}"),
            )
            .await?;
            tx.commit().await?;
            tracing::info!(id, account_ref = %account.account_ref, status = %next, "account status changed");
            Ok(Json(account))
        }
        // Nothing updated: either it doesn't exist (404) or the move isn't allowed (409).
        None => {
            let current =
                sqlx::query_scalar::<_, String>("SELECT status FROM accounts WHERE id = $1")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
            Err(AppError::Conflict(if current == next.as_str() {
                format!("account {id} is already {current}")
            } else {
                format!("account {id} is {current} and can't become {next}")
            }))
        }
    }
}
