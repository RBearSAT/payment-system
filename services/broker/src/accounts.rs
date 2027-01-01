//! Account endpoints, one collection per family (`{family}` is `bank-accounts`,
//! `external-accounts` or `billing-accounts`):
//!
//! | Method | Path                   | What                                                   |
//! |--------|------------------------|--------------------------------------------------------|
//! | POST   | `/v1/{family}`         | Open one (`active`, or a deposit `pending_funding`); 409 if it's already open |
//! | GET    | `/v1/{family}`         | List that family, newest first; `?status=&limit=`      |
//! | GET    | `/v1/{family}/{id}`    | Fetch one                                              |
//! | PATCH  | `/v1/{family}/{id}`    | Change status: `{"status": "frozen"}` etc. (admins)    |
//! | PUT    | `/v1/{family}/{id}/owner` | Give it to someone else: `{"owner": "alice"}` (admins) |
//! | GET    | `/v1/accounts`         | Every family, newest first; `?family=bank,external&status=&limit=` |
//!
//! Only the app that owns a family may change it (see `auth.rs`): Account Management the
//! Bank's accounts, External accounts the outside ones, the instruction apps the bills.
//! The instruction apps may also read bank and external accounts. Always for a signed-in
//! person. Every account has an owner. A user sees only their own (anyone else's is 404)
//! and opens accounts for themselves; an admin sees them all, may open one for someone
//! else (`"owner"` in the body), and alone may freeze, close or reassign one. There's
//! deliberately no DELETE: accounts are closed, never removed.
//!
//! An outside account or a bill is open at most once per owner; two people may each have
//! the same one, and neither learns that the other does.
//!
//! - **ACC-** (`bank_accounts`): the Broker issues the number, under the Bank's routing
//!   number (deposits) or card BIN (credit cards), and seals it. Nobody sends one.
//! - **EXT-** (`external_accounts`): the only time a full outside number reaches the
//!   Broker. It's validated, sealed to the Settlement app's public key (the Broker can't
//!   open it again), masked, and fingerprinted to spot duplicates.
//! - **BIL-** (`billing_accounts`): a bill, with a biller from the directory
//!   (`billers.rs`), paid by ACH or check as the biller is; the customer's number with
//!   the biller is sealed like an account number, and `name` is its nickname.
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
        self, Account, AccountDetails, AccountFamily, AccountKind, AccountOwnerChange,
        AccountStatus, AccountStatusChange, NewBankAccount, NewBankAccountDetails,
        NewBillingAccount, NewExternalAccount, OpeningDeposit,
    },
    bank_identity::BankIdentity,
    certificates::{AtMaturity, Certificate},
    notices::NoticeKind,
    products::{AccountProduct, ProductKind, ProductTerms},
    sensitive::Sensitive,
};
use serde::Deserialize;
use sqlx::{AssertSqlSafe, PgConnection};

use crate::{
    AppState, audit,
    auth::{self, Actor, Scope},
    error::AppError,
    fingerprint_key, notices,
};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

/// The columns of the `account_directory` view: everything about an account that may
/// leave the Broker (no sealed numbers, no fingerprints). The only text ever spliced
/// into SQL (hence `AssertSqlSafe` where it's used): constants, never input; values are
/// always bound.
pub const PUBLIC_COLUMNS: &str = "family, id, account_ref, name, currency, status, kind, \
    scheme, routing_number, account_type, sort_code, bic, country, card_brand, \
    card_exp_month, card_exp_year, credit_limit_minor, number_masked, \
    created_at, updated_at, owner, biller_id, biller_name, paid_by, balance_minor, held_minor, \
    product_id, product_name, product_version_id, product_version, apy_bps, \
    monthly_fee_minor, fee_waiver_balance_minor, min_opening_minor, overdraft_limit_minor, \
    monthly_withdrawal_limit, product_kind, term_months, penalty_days, cd_started_on, \
    cd_matures_on, cd_principal_minor, cd_at_maturity, cd_pay_out_to, cd_grace_ends";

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
            )
            .route(
                &format!("{base}/{{id}}/owner"),
                axum::routing::put(change_owner).layer(Extension(family)),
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
    pub number_masked: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub owner: String,
    pub biller_id: Option<i64>,
    pub biller_name: Option<String>,
    pub paid_by: Option<String>,
    pub balance_minor: Option<i64>,
    pub held_minor: Option<i64>,
    pub product_id: Option<i64>,
    pub product_name: Option<String>,
    pub product_version_id: Option<i64>,
    pub product_version: Option<i32>,
    pub apy_bps: Option<i32>,
    pub monthly_fee_minor: Option<i64>,
    pub fee_waiver_balance_minor: Option<i64>,
    pub min_opening_minor: Option<i64>,
    pub overdraft_limit_minor: Option<i64>,
    pub monthly_withdrawal_limit: Option<i32>,
    pub product_kind: Option<String>,
    pub term_months: Option<i32>,
    pub penalty_days: Option<i32>,
    pub cd_started_on: Option<chrono::NaiveDate>,
    pub cd_matures_on: Option<chrono::NaiveDate>,
    pub cd_principal_minor: Option<i64>,
    pub cd_at_maturity: Option<String>,
    pub cd_pay_out_to: Option<String>,
    pub cd_grace_ends: Option<chrono::NaiveDate>,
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
        let product_kind: Option<ProductKind> = parse_opt(self.product_kind)?;
        let certificate = match parse_opt::<AtMaturity>(self.cd_at_maturity)? {
            Some(at_maturity) => Some(Certificate {
                started_on: self.cd_started_on,
                matures_on: self.cd_matures_on,
                principal_minor: self.cd_principal_minor,
                at_maturity,
                pay_out_to: self.cd_pay_out_to,
                grace_ends: self.cd_grace_ends,
            }),
            None => None,
        };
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
                biller_id: self.biller_id,
                biller_name: self.biller_name,
                paid_by: parse_opt(self.paid_by)?,
                number_masked: self.number_masked,
            },
            owner: self.owner,
            created_at: self.created_at,
            updated_at: self.updated_at,
            balance_minor: self.balance_minor,
            held_minor: self.held_minor,
            certificate,
            product: match (
                self.product_id,
                self.product_name,
                self.product_version_id,
                self.product_version,
                product_kind,
            ) {
                (Some(product_id), Some(name), Some(version_id), Some(version), Some(kind)) => {
                    Some(AccountProduct {
                        product_id,
                        name,
                        kind,
                        version_id,
                        version,
                        terms: ProductTerms {
                            apy_bps: self.apy_bps.unwrap_or(0),
                            monthly_fee_minor: self.monthly_fee_minor.unwrap_or(0),
                            fee_waiver_balance_minor: self.fee_waiver_balance_minor,
                            min_opening_minor: self.min_opening_minor.unwrap_or(0),
                            overdraft_limit_minor: self.overdraft_limit_minor.unwrap_or(0),
                            monthly_withdrawal_limit: self.monthly_withdrawal_limit,
                            term_months: self.term_months,
                            penalty_days: self.penalty_days,
                        },
                    })
                }
                _ => None,
            },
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

/// One account, from the directory (inside the caller's transaction, if any). Someone
/// else's, for a user, is as missing as one that doesn't exist (404).
pub async fn load(
    conn: &mut PgConnection,
    family: AccountFamily,
    id: i64,
    scope: &Scope,
) -> Result<Account, AppError> {
    sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "SELECT {PUBLIC_COLUMNS} FROM account_directory
         WHERE family = $1 AND id = $2 AND ($3::text IS NULL OR owner = $3)"
    )))
    .bind(family.as_str())
    .bind(id)
    .bind(scope.owner())
    .fetch_one(conn)
    .await?
    .into_account()
}

/// Who a new account is for: the person signed in, or (admins only) whoever the body
/// names.
fn new_owner(actor: &Actor, requested: Option<&str>) -> Result<String, AppError> {
    let me = actor.user()?;
    match requested.map(str::trim).filter(|o| !o.is_empty()) {
        None => Ok(me.to_string()),
        Some(o) if o == me => Ok(me.to_string()),
        Some(o) => {
            actor.require_admin("open an account for someone else")?;
            if !common::users::valid_name(o) {
                return Err(AppError::BadRequest(format!(
                    "{o:?} isn't a valid user name"
                )));
            }
            Ok(o.to_string())
        }
    }
}

/// Record the opening and log it; then the caller commits.
async fn opened(tx: &mut PgConnection, actor: &Actor, account: &Account) -> Result<(), AppError> {
    let on = account
        .product
        .as_ref()
        .map(|p| format!(", on {} v{}", p.name, p.version))
        .unwrap_or_default();
    audit::record(
        tx,
        actor,
        "account.open",
        &format!("account {}", account.account_ref),
        &format!("{} account in {}{on}", account.kind, account.currency),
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
    let new = account_body(
        payload,
        r#"{"name", "details": {"kind": "deposit" | "credit_card", …}}"#,
    )?;
    // The Bank opens its own accounts; users add only accounts at other banks.
    actor.require_admin("open an account at this Bank")?;
    let owner = new_owner(&actor, new.owner.as_deref())?;
    let new = new.validate().map_err(AppError::BadRequest)?;
    let bank: &BankIdentity = &s.bank;

    let mut tx = s.db.begin().await?;
    let fp = fingerprint_key::active(&mut tx, &s.keys.fingerprints).await?;
    let mut certificate = false;
    let (account_type, version_id, limit, expiry) = match &new.details {
        NewBankAccountDetails::Deposit {
            account_type,
            product_id,
            opening_deposit,
        } => {
            let p = crate::products::for_new_deposit(&mut tx, *product_id, *account_type).await?;
            let given = opening_deposit.as_ref().map_or(0, |d| d.amount_minor);
            if given < p.min_opening_minor {
                return Err(AppError::BadRequest(format!(
                    "{} needs an opening deposit of at least {} USD",
                    p.name,
                    common::money::format_amount(p.min_opening_minor, "USD")
                )));
            }
            certificate = p.kind == ProductKind::Certificate;
            (Some(p.kind.account_type()), Some(p.version_id), None, None)
        }
        NewBankAccountDetails::CreditCard { credit_limit_minor } => (
            None,
            None,
            Some(*credit_limit_minor),
            Some(accounts::issued_card_expiry(Utc::now().date_naive())),
        ),
    };
    // Waiting for its opening deposit: one that arrives later, when its product needs one.
    let opening = match &new.details {
        NewBankAccountDetails::Deposit {
            opening_deposit, ..
        } => opening_deposit.clone(),
        NewBankAccountDetails::CreditCard { .. } => None,
    };
    let pending = match (&opening, version_id) {
        (Some(d), Some(v)) if !d.is_cash() => crate::products::min_opening(&mut tx, v).await? > 0,
        _ => false,
    };
    let status = if pending {
        AccountStatus::PendingFunding
    } else {
        AccountStatus::Active
    };
    let account_ref = new_ref(&mut tx, AccountFamily::Bank).await?;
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
        let number = Sensitive::new(match &new.details {
            NewBankAccountDetails::Deposit { .. } => BankIdentity::random_account_number(),
            NewBankAccountDetails::CreditCard { .. } => bank.random_card_number(),
        });
        let fingerprint = fp.of(&Sensitive::new(format!("bank:{}", number.expose())));
        let sealed = seal(&s, &account_ref, &number)?;
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO bank_accounts (account_ref, name, kind, routing_number, account_type,
                 credit_limit_minor, card_exp_month, card_exp_year, number_sealed, number_masked,
                 fingerprint, owner, product_version_id, status)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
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
        .bind(&owner)
        .bind(version_id)
        .bind(status.as_str())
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
    if certificate {
        // Before its opening deposit: that starts its term.
        crate::certificates::open(&mut tx, &account_ref).await?;
    }
    let account = load(&mut tx, AccountFamily::Bank, id, &Scope::All).await?;
    crate::bindings::bind_parties(&mut tx, &s.keys.binder, &[account.account_ref.as_str()]).await?;
    opened(&mut tx, &actor, &account).await?;
    if let Some(d) = &opening {
        fund_opening(&s, &mut tx, &actor, &account, d).await?;
    }
    let account = load(&mut tx, AccountFamily::Bank, id, &Scope::All).await?;
    tx.commit().await?;
    tracing::info!(id, account_ref = %account.account_ref, kind = %account.kind, status = %account.status, "bank account opened");
    Ok((StatusCode::CREATED, Json(account)))
}

/// A new deposit's opening deposit: cash, posted now; or a transfer from one of its
/// owner's own accounts (by book from a deposit, by ACH from a US bank account), made as
/// an instruction like any other, which funds it when it's posted.
async fn fund_opening(
    s: &AppState,
    tx: &mut PgConnection,
    actor: &Actor,
    account: &Account,
    d: &OpeningDeposit,
) -> Result<(), AppError> {
    let r = account.account_ref.as_str();
    let amount = common::money::format_amount(d.amount_minor, "USD");
    if d.is_cash() {
        crate::ledger::post_entry(
            tx,
            "cash_deposit",
            None,
            actor.user()?,
            "opening deposit",
            "USD",
            &[
                (r, d.amount_minor),
                (crate::ledger::GL_CASH, -d.amount_minor),
            ],
        )
        .await?;
        return audit::record(
            tx,
            actor,
            "ledger.cash_deposit",
            &format!("account {r}"),
            &format!("{amount} USD paid in: opening deposit"),
        )
        .await;
    }
    // The source: the owner's own deposit or US bank account. (Nobody else's: the
    // money is theirs to move.)
    let source: Option<(String, String)> =
        sqlx::query_as("SELECT kind, owner FROM account_directory WHERE account_ref = $1")
            .bind(&d.source)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((kind, owner)) = source else {
        return Err(AppError::BadRequest(format!(
            "the opening deposit's source {} doesn't exist",
            d.source
        )));
    };
    if owner != account.owner {
        return Err(AppError::BadRequest(format!(
            "the opening deposit must come from one of {}'s own accounts",
            account.owner
        )));
    }
    if kind != AccountKind::Deposit.as_str() && kind != AccountKind::UsBank.as_str() {
        return Err(AppError::BadRequest(
            "the opening deposit comes from a deposit (ACC-) or a US bank account (EXT-)".into(),
        ));
    }
    let new = common::instructions::NewInstruction {
        kind: common::instructions::InstructionKind::Transfer,
        amount_minor: d.amount_minor,
        currency: "USD".into(),
        debtor_account: d.source.clone(),
        creditor_account: r.to_string(),
        reference: "opening deposit".into(),
        fx_quote_id: None,
        payment_date: None,
    }
    .normalized()
    .map_err(AppError::BadRequest)?;
    let instruction = crate::instructions::insert_in(
        tx,
        s,
        common::instructions::Collection::Instructions,
        actor,
        actor.user()?,
        &format!("opening-{r}"),
        new,
    )
    .await?;
    tracing::info!(
        account_ref = r,
        instruction_id = instruction.id,
        "opening deposit on its way"
    );
    Ok(())
}

// ---- POST /v1/external-accounts ----

async fn create_external(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<NewExternalAccount>, JsonRejection>,
) -> Result<(StatusCode, Json<Account>), AppError> {
    let new = account_body(payload, r#"{"name", "currency", "details": {"kind", …}}"#)?;
    let owner = new_owner(&actor, new.owner.as_deref())?;
    let valid = new.validate(&s.bank).map_err(AppError::BadRequest)?;

    let mut tx = s.db.begin().await?;
    let fp = fingerprint_key::active(&mut tx, &s.keys.fingerprints).await?;
    let fingerprint = fp.of(&valid.identity);
    // Someone at this Bank: the fingerprint their deposit account has, to pay it by book.
    let book_fingerprint = valid.book_identity.as_ref().map(|i| fp.of(i));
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
             sealed_ref, owner, book_fingerprint)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $1, $17,
                 $18)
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
    .bind(&owner)
    .bind(&book_fingerprint)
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
            return Err(
                already_open(&s, AccountFamily::External, &owner, &fingerprint, what).await,
            );
        }
        Err(e) => return Err(e.into()),
    };
    let account = load(&mut tx, AccountFamily::External, id, &Scope::All).await?;
    crate::bindings::bind_parties(&mut tx, &s.keys.binder, &[account.account_ref.as_str()]).await?;
    opened(&mut tx, &actor, &account).await?;
    tx.commit().await?;
    tracing::info!(id, account_ref = %account.account_ref, kind = %account.kind, "external account opened");
    Ok((StatusCode::CREATED, Json(account)))
}

/// Same fingerprint as one of the owner's open accounts: say which one, never the number.
/// (Only the owner's own: other people's are never mentioned.)
async fn already_open(
    s: &AppState,
    family: AccountFamily,
    owner: &str,
    fingerprint: &[u8],
    what: &str,
) -> AppError {
    let existing: Result<Option<String>, _> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT account_ref FROM {} WHERE owner = $1 AND fingerprint = $2 AND status <> 'closed'",
        table(family)
    )))
    .bind(owner)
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
    let new = account_body(payload, r#"{"biller_id", "customer_number", "nickname"}"#)?;
    let owner = new_owner(&actor, new.owner.as_deref())?;
    let new = new.validate().map_err(AppError::BadRequest)?;

    let mut tx = s.db.begin().await?;
    let fp = fingerprint_key::active(&mut tx, &s.keys.fingerprints).await?;
    let fingerprint = fp.of(&new.identity);
    // The biller, from the directory: locked so it can't be retired meanwhile. A retired
    // one, or someone else's private one (paid by check, not yet shared), is as missing
    // as one that doesn't exist; an admin may use any active one.
    let biller: Option<String> = sqlx::query_scalar(
        "SELECT name FROM billers
         WHERE id = $1 AND status = 'active' AND (added_by IS NULL OR added_by = $2 OR $3)
         FOR SHARE",
    )
    .bind(new.biller_id)
    .bind(actor.user()?)
    .bind(actor.is_admin())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(biller) = biller else {
        return Err(AppError::BadRequest(format!(
            "biller {} isn't in the directory: search for it, or add it",
            new.biller_id
        )));
    };
    // A bill moved here by a merge kept the fingerprint taken with its old biller: check
    // against what this one would have had with each biller merged into this one.
    let merged: Vec<i64> = sqlx::query_scalar("SELECT id FROM billers WHERE merged_into = $1")
        .bind(new.biller_id)
        .fetch_all(&mut *tx)
        .await?;
    if !merged.is_empty() {
        let earlier: Vec<Vec<u8>> = merged
            .iter()
            .map(|m| fp.of(&common::accounts::bill_identity(*m, &new.number)))
            .collect();
        let open: Option<String> = sqlx::query_scalar(
            "SELECT account_ref FROM billing_accounts
             WHERE owner = $1 AND fingerprint = ANY($2) AND status <> 'closed'
             LIMIT 1",
        )
        .bind(&owner)
        .bind(&earlier)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(r) = open {
            return Err(AppError::Conflict(format!(
                "this bill is already open as {r}"
            )));
        }
    }
    let name = new.nickname.clone().unwrap_or(biller);
    let account_ref = new_ref(&mut tx, AccountFamily::Billing).await?;
    let sealed = seal(&s, &account_ref, &new.number)?;
    let id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO billing_accounts (account_ref, name, biller_id, number_sealed,
             number_masked, fingerprint, owner)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING id",
    )
    .bind(&account_ref)
    .bind(&name)
    .bind(new.biller_id)
    .bind(&sealed)
    .bind(&new.number_masked)
    .bind(&fingerprint)
    .bind(&owner)
    .fetch_one(&mut *tx)
    .await;
    let id = match id {
        Ok(id) => id,
        Err(sqlx::Error::Database(ref db)) if db.is_unique_violation() => {
            drop(tx);
            return Err(already_open(
                &s,
                AccountFamily::Billing,
                &owner,
                &fingerprint,
                "this bill",
            )
            .await);
        }
        Err(e) => return Err(e.into()),
    };
    let account = load(&mut tx, AccountFamily::Billing, id, &Scope::All).await?;
    crate::bindings::bind_parties(&mut tx, &s.keys.binder, &[account.account_ref.as_str()]).await?;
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
    scope: &Scope,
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
           AND ($4::text IS NULL OR owner = $4)
         ORDER BY created_at DESC, account_ref DESC
         LIMIT $3"
    )))
    .bind(families)
    .bind(status.map(AccountStatus::as_str))
    .bind(limit)
    .bind(scope.owner())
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
    Extension(actor): Extension<Actor>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Vec<Account>>, AppError> {
    let scope = actor.scope()?;
    let Query(p) = params.map_err(AppError::bad_query)?;
    query_list(&s, &scope, Some(vec![family.as_str()]), p.status, p.limit).await
}

async fn list_all(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    params: Result<Query<ListAllParams>, QueryRejection>,
) -> Result<Json<Vec<Account>>, AppError> {
    let scope = actor.scope()?;
    let Query(p) = params.map_err(AppError::bad_query)?;
    let families = match p.family.as_deref() {
        None | Some("") => None,
        Some(list) => Some(
            list.split(',')
                .map(|f| f.trim().parse::<AccountFamily>().map(AccountFamily::as_str))
                .collect::<Result<Vec<_>, _>>()
                .map_err(AppError::BadRequest)?,
        ),
    };
    query_list(&s, &scope, families, p.status, p.limit).await
}

async fn fetch(
    State(s): State<AppState>,
    Extension(family): Extension<AccountFamily>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<Account>, AppError> {
    let scope = actor.scope()?;
    let mut conn = s.db.acquire().await?;
    Ok(Json(load(&mut conn, family, id, &scope).await?))
}

/// What a notice tells an account's owner when an admin moves it to `next`.
fn status_notice(account_ref: &str, next: AccountStatus) -> String {
    match next {
        AccountStatus::Frozen => format!(
            "{account_ref} was frozen by the Bank: nothing can be paid in or out until it's unfrozen."
        ),
        AccountStatus::Active => format!("{account_ref} was unfrozen: it works as before."),
        AccountStatus::Closed => format!("{account_ref} was closed by the Bank."),
        other => format!("{account_ref} is now {other}."),
    }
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
    actor.require_admin("freeze, unfreeze or close accounts")?;
    let Json(change) = payload.map_err(AppError::bad_body)?;
    let next = change.status;
    let from: Vec<&str> = AccountStatus::allowed_from(next)
        .into_iter()
        .map(AccountStatus::as_str)
        .collect();
    let table = table(family);

    let mut tx = s.db.begin().await?;
    if family == AccountFamily::Bank && next == AccountStatus::Closed {
        require_empty_to_close(&mut tx, id).await?;
    }
    // A dormant deposit frozen or closed is no longer dormant (only the Bank's own have
    // the column; `next` is never dormant: only the Broker makes a deposit so).
    let undormant = if family == AccountFamily::Bank {
        ", dormant_since = NULL"
    } else {
        ""
    };
    let updated: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "UPDATE {table} SET status = $1{undormant}, updated_at = now()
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
            let account = load(&mut tx, family, id, &Scope::All).await?;
            notices::tell(
                &mut tx,
                &account.owner,
                NoticeKind::Status,
                Some(&account_ref),
                None,
                &status_notice(&account_ref, next),
            )
            .await?;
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

/// A deposit closes only once it holds nothing and nothing is on its way from or into
/// it: 409 otherwise, saying what's left. Its ledger lock is held to the commit, so an
/// instruction can't slip in between this check and the close (instructions take the
/// same lock, then look again whether the account is still open).
async fn require_empty_to_close(conn: &mut PgConnection, id: i64) -> Result<(), AppError> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT account_ref, kind FROM bank_accounts WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
    let Some((account_ref, kind)) = row else {
        return Ok(()); // the update finds nothing either: 404
    };
    if kind != AccountKind::Deposit.as_str() {
        return Ok(());
    }
    crate::ledger::lock(conn, &[&account_ref]).await?;
    let in_flight: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM payment_instructions
         WHERE (debtor_account = $1 OR creditor_account = $1)
           AND status IN ('pending', 'submitted')",
    )
    .bind(&account_ref)
    .fetch_one(&mut *conn)
    .await?;
    if in_flight > 0 {
        return Err(AppError::Conflict(format!(
            "{account_ref} can't be closed while {in_flight} instruction{} from or into it \
             {} still pending or awaiting the bank: let {} finish, or cancel {}, first",
            if in_flight == 1 { "" } else { "s" },
            if in_flight == 1 { "is" } else { "are" },
            if in_flight == 1 { "it" } else { "them" },
            if in_flight == 1 { "it" } else { "them" },
        )));
    }
    let balance = crate::ledger::posted(conn, &account_ref).await?;
    if balance != 0 {
        let amount = common::money::format_amount(balance.abs(), "USD");
        return Err(AppError::Conflict(if balance > 0 {
            format!(
                "{account_ref} still holds {amount} USD: move it to another account (a \
                 transfer or a payment) before closing it"
            )
        } else {
            format!(
                "{account_ref} is overdrawn by {amount} USD: it must be brought back to \
                 0.00 before it can be closed"
            )
        }));
    }
    Ok(())
}

/// An account changes hands only once nobody but its new owner has a payment pending from
/// or into it: 409 otherwise, naming them. Its submitter could still change or cancel
/// such a payment, and on its date it would move the new owner's money. Payments booked
/// into it from someone else's payee (`book_account`) aren't counted: they're money
/// arriving, whoever the account belongs to.
///
/// The caller holds the account `FOR UPDATE`. A new instruction takes it `FOR SHARE`
/// (`account_checks::load`), so one being made now either commits first (and is counted
/// here) or waits, then sees the new owner. One already pending is counted whatever is
/// happening to it, so the instructions aren't locked (the book poster locks an
/// instruction, then its accounts: the other order here could deadlock with it).
async fn require_none_pending_for_others(
    conn: &mut PgConnection,
    account_ref: &str,
    new_owner: &str,
) -> Result<(), AppError> {
    let pending: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM payment_instructions
         WHERE (debtor_account = $1 OR creditor_account = $1)
           AND status = 'pending' AND submitted_by <> $2
         ORDER BY id DESC",
    )
    .bind(account_ref)
    .bind(new_owner)
    .fetch_all(&mut *conn)
    .await?;
    if pending.is_empty() {
        return Ok(());
    }
    const SHOWN: usize = 10;
    let mut ids: Vec<String> = pending
        .iter()
        .take(SHOWN)
        .map(|i| format!("#{i}"))
        .collect();
    if pending.len() > SHOWN {
        ids.push(format!("and {} more", pending.len() - SHOWN));
    }
    Err(AppError::Conflict(format!(
        "{account_ref} can't go to {new_owner} while {} pending payment{} from or into it \
         {} made by someone else ({}): cancel {} first",
        pending.len(),
        if pending.len() == 1 { "" } else { "s" },
        if pending.len() == 1 { "was" } else { "were" },
        ids.join(", "),
        if pending.len() == 1 { "it" } else { "them" },
    )))
}

/// `PUT /v1/{family}/{id}/owner`: an admin gives the account to someone else. It keeps
/// its number, status and history; instructions already made keep who submitted them.
/// 409 if the new owner already has the same outside account or bill open, or while
/// someone else has a payment pending from or into it
/// ([`require_none_pending_for_others`]).
async fn change_owner(
    State(s): State<AppState>,
    Extension(family): Extension<AccountFamily>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<AccountOwnerChange>, JsonRejection>,
) -> Result<Json<Account>, AppError> {
    actor.require_admin("give an account to someone else")?;
    let Json(change) = payload.map_err(AppError::bad_body)?;
    let owner = change.owner.trim();
    if !common::users::valid_name(owner) {
        return Err(AppError::BadRequest(format!(
            "{owner:?} isn't a valid user name"
        )));
    }
    let table = table(family);

    let mut tx = s.db.begin().await?;
    let before: Option<(String, String)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT account_ref, owner FROM {table} WHERE id = $1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((account_ref, previous)) = before else {
        return Err(AppError::NotFound);
    };
    if previous == owner {
        return Err(AppError::Conflict(format!(
            "account {account_ref} already belongs to {owner}"
        )));
    }
    require_none_pending_for_others(&mut tx, &account_ref, owner).await?;
    let updated = sqlx::query(AssertSqlSafe(format!(
        "UPDATE {table} SET owner = $1, updated_at = now() WHERE id = $2"
    )))
    .bind(owner)
    .bind(id)
    .execute(&mut *tx)
    .await;
    match updated {
        Ok(_) => {}
        Err(sqlx::Error::Database(ref db)) if db.is_unique_violation() => {
            return Err(AppError::Conflict(format!(
                "{owner} already has this account open, and can't have it twice"
            )));
        }
        Err(e) => return Err(e.into()),
    }
    audit::record(
        &mut tx,
        &actor,
        "account.owner",
        &format!("account {account_ref}"),
        &format!("from {previous} to {owner}"),
    )
    .await?;
    // Each owner learns only their own side: not who it went to, or came from.
    notices::tell(
        &mut tx,
        &previous,
        NoticeKind::Owner,
        Some(&account_ref),
        None,
        &format!("{account_ref} was given to someone else by the Bank: it's no longer yours."),
    )
    .await?;
    notices::tell(
        &mut tx,
        owner,
        NoticeKind::Owner,
        Some(&account_ref),
        None,
        &format!("{account_ref} is now yours: the Bank gave it to you."),
    )
    .await?;
    let account = load(&mut tx, family, id, &Scope::All).await?;
    tx.commit().await?;
    tracing::info!(id, account_ref = %account.account_ref, owner, "account given to someone else");
    Ok(Json(account))
}
