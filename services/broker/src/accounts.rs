//! Account endpoints, one collection per family (`{family}` is `bank-accounts`,
//! `external-accounts` or `billing-accounts`):
//!
//! | Method | Path                   | What                                                   |
//! |--------|------------------------|--------------------------------------------------------|
//! | POST   | `/v1/{family}`         | Open one (starts `active`); 409 if it's already open   |
//! | GET    | `/v1/{family}`         | List that family, newest first; `?status=&limit=`      |
//! | GET    | `/v1/{family}/{id}`    | Fetch one                                              |
//! | PATCH  | `/v1/{family}/{id}`    | Change status: `{"status": "frozen"}` etc.             |
//! | GET    | `/v1/accounts`         | Every family, newest first; `?family=bank,external&status=&limit=` |
//!
//! Only the components may use these (`APP_TOKEN`; see `auth.rs`). There's deliberately
//! no DELETE: accounts are closed, never removed.
//!
//! - **ACC-** (`bank_accounts`): the Broker issues the number, under the Bank's routing
//!   number (deposits) or card BIN (credit cards), and seals it. Nobody sends one.
//! - **EXT-** (`external_accounts`): the only time a full outside number reaches the
//!   Broker. It's validated, sealed to the Settlement app's public key (the Broker can't
//!   open it again), masked, and fingerprinted to spot duplicates.
//! - **BIL-** (`billing_accounts`): a biller, paid into an active EXT- US bank account;
//!   the customer's number with the biller is sealed like an account number.
//!
//! Responses, logs and error messages only ever contain references and masked numbers.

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
use common::{
    accounts::{
        self, Account, AccountDetails, AccountFamily, AccountKind, AccountStatus,
        AccountStatusChange, NewBankAccount, NewBankAccountDetails, NewBillingAccount,
        NewExternalAccount,
    },
    bank_identity::BankIdentity,
    sensitive::Sensitive,
};
use serde::Deserialize;
use sqlx::{AssertSqlSafe, PgConnection};

use crate::{
    AppState, audit,
    auth::{self, Actor},
    error::AppError,
};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

/// The columns of the `account_directory` view: everything about an account that may
/// leave the Broker (no sealed numbers, no fingerprints). The only text ever spliced
/// into SQL (hence `AssertSqlSafe` where it's used): constants, never input; values are
/// always bound.
pub const PUBLIC_COLUMNS: &str = "family, id, account_ref, name, currency, status, kind, \
    scheme, routing_number, account_type, sort_code, bic, country, card_brand, \
    card_exp_month, card_exp_year, credit_limit_minor, linked_account, number_masked, \
    created_at, updated_at";

/// Each family's own table (constants, so they're safe to splice into SQL).
pub fn table(family: AccountFamily) -> &'static str {
    match family {
        AccountFamily::Bank => "bank_accounts",
        AccountFamily::External => "external_accounts",
        AccountFamily::Billing => "billing_accounts",
    }
}

pub fn routes(state: AppState) -> Router<AppState> {
    let mut router = Router::new().route("/v1/accounts", get(list_all));
    for family in AccountFamily::ALL {
        let base = format!("/v1/{}", family.path());
        let create = match family {
            AccountFamily::Bank => axum::routing::post(create_bank),
            AccountFamily::External => axum::routing::post(create_external),
            AccountFamily::Billing => axum::routing::post(create_billing),
        };
        router = router
            .route(
                &base,
                get(list_family).merge(create).layer(Extension(family)),
            )
            .route(
                &format!("{base}/{{id}}"),
                get(fetch).patch(change_status).layer(Extension(family)),
            );
    }
    router.route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

/// A row of `account_directory`: enums are TEXT, parsed by `into_account`.
#[derive(sqlx::FromRow)]
pub struct Row {
    pub family: String,
    pub id: i64,
    pub account_ref: String,
    pub name: String,
    pub currency: String,
    pub status: String,
    pub kind: String,
    pub scheme: Option<String>,
    pub routing_number: Option<String>,
    pub account_type: Option<String>,
    pub sort_code: Option<String>,
    pub bic: Option<String>,
    pub country: Option<String>,
    pub card_brand: Option<String>,
    pub card_exp_month: Option<i16>,
    pub card_exp_year: Option<i16>,
    pub credit_limit_minor: Option<i64>,
    pub linked_account: Option<String>,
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
        let kind: AccountKind = self.kind.parse().map_err(AppError::Internal)?;
        let family: AccountFamily = self.family.parse().map_err(AppError::Internal)?;
        if kind.family() != family {
            return Err(AppError::Internal(format!(
                "account {} is a {kind} in the {family} family",
                self.account_ref
            )));
        }
        Ok(Account {
            id: self.id,
            account_ref: self.account_ref,
            name: self.name,
            currency: self.currency,
            status: self.status.parse().map_err(AppError::Internal)?,
            kind,
            details: AccountDetails {
                routing_number: self.routing_number,
                account_type: parse_opt(self.account_type)?,
                scheme: parse_opt(self.scheme)?,
                sort_code: self.sort_code,
                bic: self.bic,
                country: self.country,
                card_brand: parse_opt(self.card_brand)?,
                card_exp_month: month,
                card_exp_year: year,
                credit_limit_minor: self.credit_limit_minor,
                linked_account: self.linked_account,
                number_masked: self.number_masked,
            },
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

/// The JSON error for a body that isn't the expected account. Not `e.body_text()`: a
/// JSON type error can quote the value it choked on, which could be a card number sent
/// as a JSON number.
fn account_body<T>(payload: Result<Json<T>, JsonRejection>, shape: &str) -> Result<T, AppError> {
    payload
        .map(|Json(v)| v)
        .map_err(|_| AppError::BadRequest(format!("the body must be an account: {shape}")))
}

/// A new reference in `family`, registered in `account_refs`. It comes before the
/// number is sealed: the seal is bound to it.
async fn new_ref(conn: &mut PgConnection, family: AccountFamily) -> Result<String, AppError> {
    let n: i64 = sqlx::query_scalar("SELECT nextval('account_ref_seq')")
        .fetch_one(&mut *conn)
        .await?;
    let account_ref = family.reference(n);
    sqlx::query("INSERT INTO account_refs (account_ref, family) VALUES ($1, $2)")
        .bind(&account_ref)
        .bind(family.as_str())
        .execute(&mut *conn)
        .await?;
    Ok(account_ref)
}

fn seal(s: &AppState, account_ref: &str, number: &Sensitive) -> Result<Vec<u8>, AppError> {
    s.keys
        .sealing
        .seal(account_ref, number)
        .map_err(|e| AppError::Internal(e.to_string()))
}

/// One account, from the directory (inside the caller's transaction, if any).
async fn load(
    conn: &mut PgConnection,
    family: AccountFamily,
    id: i64,
) -> Result<Account, AppError> {
    sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "SELECT {PUBLIC_COLUMNS} FROM account_directory WHERE family = $1 AND id = $2"
    )))
    .bind(family.as_str())
    .bind(id)
    .fetch_one(conn)
    .await?
    .into_account()
}

/// Record the opening and log it; then the caller commits.
async fn opened(tx: &mut PgConnection, actor: &Actor, account: &Account) -> Result<(), AppError> {
    audit::record(
        tx,
        actor,
        "account.open",
        &format!("account {}", account.account_ref),
        &format!("{} account in {}", account.kind, account.currency),
    )
    .await
}

// ---- POST /v1/bank-accounts ----

/// How many random numbers to try before giving up on issuing one.
const ISSUE_ATTEMPTS: usize = 10;

async fn create_bank(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<NewBankAccount>, JsonRejection>,
) -> Result<(StatusCode, Json<Account>), AppError> {
    actor.user()?;
    let new = account_body(
        payload,
        r#"{"name", "details": {"kind": "deposit" | "credit_card", …}}"#,
    )?
    .validate()
    .map_err(AppError::BadRequest)?;
    let bank: &BankIdentity = &s.bank;

    let mut tx = s.db.begin().await?;
    let account_ref = new_ref(&mut tx, AccountFamily::Bank).await?;
    let (account_type, limit, expiry) = match new.details {
        NewBankAccountDetails::Deposit { account_type } => (Some(account_type), None, None),
        NewBankAccountDetails::CreditCard { credit_limit_minor } => (
            None,
            Some(credit_limit_minor),
            Some(accounts::issued_card_expiry(Utc::now().date_naive())),
        ),
    };
    let (month, year) = match expiry {
        Some((m, y)) => (
            Some(i16::from(m)),
            Some(i16::try_from(y).map_err(|_| AppError::Internal("bad expiry".into()))?),
        ),
        None => (None, None),
    };
    // A random number, drawn again if it's already been issued (the unique fingerprint
    // says so, without anyone seeing the number). Clashes are rare until the card BIN is
    // nearly full; after ISSUE_ATTEMPTS in a row, give up rather than loop.
    let mut issued = None;
    for _ in 0..ISSUE_ATTEMPTS {
        let number = Sensitive::new(match new.details {
            NewBankAccountDetails::Deposit { .. } => BankIdentity::random_account_number(),
            NewBankAccountDetails::CreditCard { .. } => bank.random_card_number(),
        });
        let fingerprint = s
            .keys
            .fingerprints
            .fingerprint(&Sensitive::new(format!("bank:{}", number.expose())));
        let sealed = seal(&s, &account_ref, &number)?;
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO bank_accounts (account_ref, name, kind, routing_number, account_type,
                 credit_limit_minor, card_exp_month, card_exp_year, number_sealed, number_masked,
                 fingerprint)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (fingerprint) DO NOTHING
             RETURNING id",
        )
        .bind(&account_ref)
        .bind(&new.name)
        .bind(new.kind().as_str())
        .bind(&bank.routing_number)
        .bind(account_type.map(|t| t.as_str()))
        .bind(limit)
        .bind(month)
        .bind(year)
        .bind(&sealed)
        .bind(number.masked())
        .bind(&fingerprint)
        .fetch_optional(&mut *tx)
        .await?;
        if id.is_some() {
            issued = id;
            break;
        }
        tracing::warn!(account_ref = %account_ref, "issued number already taken; drawing another");
    }
    let Some(id) = issued else {
        return Err(AppError::Conflict(format!(
            "couldn't find a free {} number: the Bank may have run out",
            new.kind().label()
        )));
    };
    let account = load(&mut tx, AccountFamily::Bank, id).await?;
    opened(&mut tx, &actor, &account).await?;
    tx.commit().await?;
    tracing::info!(id, account_ref = %account.account_ref, kind = %account.kind, "bank account opened");
    Ok((StatusCode::CREATED, Json(account)))
}

// ---- POST /v1/external-accounts ----

async fn create_external(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<NewExternalAccount>, JsonRejection>,
) -> Result<(StatusCode, Json<Account>), AppError> {
    actor.user()?;
    let new = account_body(payload, r#"{"name", "currency", "details": {"kind", …}}"#)?;
    let valid = new
        .validate(Utc::now().date_naive(), &s.bank)
        .map_err(AppError::BadRequest)?;
    let fingerprint = s.keys.fingerprints.fingerprint(&valid.identity);

    let mut tx = s.db.begin().await?;
    let account_ref = new_ref(&mut tx, AccountFamily::External).await?;
    let sealed = seal(&s, &account_ref, &valid.number)?;
    let d = &valid.details;
    // Validation keeps the year within 2000–2100; checked anyway rather than wrapped.
    let card_exp_year = d
        .card_exp_year
        .map(i16::try_from)
        .transpose()
        .map_err(|_| AppError::BadRequest("card expiry year is out of range".into()))?;
    let id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO external_accounts (account_ref, name, currency, kind, scheme,
             routing_number, account_type, sort_code, bic, country, card_brand,
             card_exp_month, card_exp_year, number_sealed, number_masked, fingerprint,
             sealed_ref)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $1)
         RETURNING id",
    )
    .bind(&account_ref)
    .bind(&valid.name)
    .bind(&valid.currency)
    .bind(valid.kind.as_str())
    .bind(d.scheme.map(|s| s.as_str()))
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
    let id = match id {
        Ok(id) => id,
        Err(sqlx::Error::Database(ref db)) if db.is_unique_violation() => {
            drop(tx);
            let what = if valid.kind == AccountKind::Card {
                "this card"
            } else {
                "this bank account"
            };
            return Err(already_open(&s, AccountFamily::External, &fingerprint, what).await);
        }
        Err(e) => return Err(e.into()),
    };
    let account = load(&mut tx, AccountFamily::External, id).await?;
    opened(&mut tx, &actor, &account).await?;
    tx.commit().await?;
    tracing::info!(id, account_ref = %account.account_ref, kind = %account.kind, "external account opened");
    Ok((StatusCode::CREATED, Json(account)))
}

/// Same fingerprint as an open account: say which one, never the number.
async fn already_open(
    s: &AppState,
    family: AccountFamily,
    fingerprint: &[u8],
    what: &str,
) -> AppError {
    let existing: Result<Option<String>, _> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT account_ref FROM {} WHERE fingerprint = $1 AND status <> 'closed'",
        table(family)
    )))
    .bind(fingerprint)
    .fetch_optional(&s.db)
    .await;
    match existing {
        Ok(Some(r)) => AppError::Conflict(format!("{what} is already open as {r}")),
        Ok(None) => AppError::Conflict(format!("{what} is already open")),
        Err(e) => e.into(),
    }
}

// ---- POST /v1/billing-accounts ----

async fn create_billing(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<NewBillingAccount>, JsonRejection>,
) -> Result<(StatusCode, Json<Account>), AppError> {
    actor.user()?;
    let new = account_body(payload, r#"{"name", "linked_account", "customer_number"}"#)?
        .validate()
        .map_err(AppError::BadRequest)?;
    let fingerprint = s.keys.fingerprints.fingerprint(&new.identity);

    let mut tx = s.db.begin().await?;
    // The biller's bank account: locked so it can't be frozen or closed meanwhile.
    let linked: Option<(String, String)> = sqlx::query_as(
        "SELECT kind, status FROM external_accounts WHERE account_ref = $1 FOR SHARE",
    )
    .bind(&new.linked_account)
    .fetch_optional(&mut *tx)
    .await?;
    match linked {
        None => {
            return Err(AppError::BadRequest(format!(
                "bank account {} doesn't exist",
                new.linked_account
            )));
        }
        Some((kind, _)) if kind != AccountKind::UsBank.as_str() => {
            return Err(AppError::BadRequest(format!(
                "a biller is paid by ACH: {} must be a US bank account",
                new.linked_account
            )));
        }
        Some((_, status)) if status != AccountStatus::Active.as_str() => {
            return Err(AppError::BadRequest(format!(
                "bank account {} is {status}",
                new.linked_account
            )));
        }
        Some(_) => {}
    }
    let account_ref = new_ref(&mut tx, AccountFamily::Billing).await?;
    let sealed = seal(&s, &account_ref, &new.number)?;
    let id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO billing_accounts (account_ref, name, linked_account, number_sealed,
             number_masked, fingerprint)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id",
    )
    .bind(&account_ref)
    .bind(&new.name)
    .bind(&new.linked_account)
    .bind(&sealed)
    .bind(&new.number_masked)
    .bind(&fingerprint)
    .fetch_one(&mut *tx)
    .await;
    let id = match id {
        Ok(id) => id,
        Err(sqlx::Error::Database(ref db)) if db.is_unique_violation() => {
            drop(tx);
            return Err(already_open(&s, AccountFamily::Billing, &fingerprint, "this bill").await);
        }
        Err(e) => return Err(e.into()),
    };
    let account = load(&mut tx, AccountFamily::Billing, id).await?;
    opened(&mut tx, &actor, &account).await?;
    tx.commit().await?;
    tracing::info!(id, account_ref = %account.account_ref, "billing account added");
    Ok((StatusCode::CREATED, Json(account)))
}

// ---- Lists ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    status: Option<AccountStatus>,
    limit: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListAllParams {
    /// Comma-separated families; all if absent.
    family: Option<String>,
    status: Option<AccountStatus>,
    limit: Option<i64>,
}

async fn query_list(
    s: &AppState,
    families: Option<Vec<&'static str>>,
    status: Option<AccountStatus>,
    limit: Option<i64>,
) -> Result<Json<Vec<Account>>, AppError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let rows = sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "SELECT {PUBLIC_COLUMNS} FROM account_directory
         WHERE ($1::text[] IS NULL OR family = ANY($1))
           AND ($2::text IS NULL OR status = $2)
         ORDER BY created_at DESC, account_ref DESC
         LIMIT $3"
    )))
    .bind(families)
    .bind(status.map(AccountStatus::as_str))
    .bind(limit)
    .fetch_all(&s.db)
    .await?;
    let accounts = rows
        .into_iter()
        .map(Row::into_account)
        .collect::<Result<_, _>>()?;
    Ok(Json(accounts))
}

async fn list_family(
    State(s): State<AppState>,
    Extension(family): Extension<AccountFamily>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Vec<Account>>, AppError> {
    let Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    query_list(&s, Some(vec![family.as_str()]), p.status, p.limit).await
}

async fn list_all(
    State(s): State<AppState>,
    params: Result<Query<ListAllParams>, QueryRejection>,
) -> Result<Json<Vec<Account>>, AppError> {
    let Query(p) = params.map_err(|e| AppError::BadRequest(e.body_text()))?;
    let families = match p.family.as_deref() {
        None | Some("") => None,
        Some(list) => Some(
            list.split(',')
                .map(|f| f.trim().parse::<AccountFamily>().map(AccountFamily::as_str))
                .collect::<Result<Vec<_>, _>>()
                .map_err(AppError::BadRequest)?,
        ),
    };
    query_list(&s, families, p.status, p.limit).await
}

async fn fetch(
    State(s): State<AppState>,
    Extension(family): Extension<AccountFamily>,
    Path(id): Path<i64>,
) -> Result<Json<Account>, AppError> {
    let mut conn = s.db.acquire().await?;
    Ok(Json(load(&mut conn, family, id).await?))
}

/// Change an account's status if the lifecycle allows it. The update only applies when the
/// current status is one `next` may come from, so the check and the change are one
/// atomic step and concurrent requests can't both win.
async fn change_status(
    State(s): State<AppState>,
    Extension(family): Extension<AccountFamily>,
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
    let table = table(family);

    let mut tx = s.db.begin().await?;
    let updated: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "UPDATE {table} SET status = $1, updated_at = now()
         WHERE id = $2 AND status = ANY($3)
         RETURNING account_ref"
    )))
    .bind(next.as_str())
    .bind(id)
    .bind(&from)
    .fetch_optional(&mut *tx)
    .await?;
    // (No duplicate check needed: frozen accounts still count as open, so no status
    // change can make two open accounts share a fingerprint.)

    match updated {
        Some(account_ref) => {
            audit::record(
                &mut tx,
                &actor,
                "account.status",
                &format!("account {account_ref}"),
                &format!("now {next}"),
            )
            .await?;
            let account = load(&mut tx, family, id).await?;
            tx.commit().await?;
            tracing::info!(id, account_ref = %account.account_ref, status = %next, "account status changed");
            Ok(Json(account))
        }
        // Nothing updated: either it doesn't exist (404) or the move isn't allowed (409).
        None => {
            let current = sqlx::query_scalar::<_, String>(AssertSqlSafe(format!(
                "SELECT status FROM {table} WHERE id = $1"
            )))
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
