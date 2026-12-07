//! Account Management's JSON API for the React frontend's accounts page (under
//! `/accounts/api`; the statement is in `pages`):
//!
//! | Method | Path                      | What                                              |
//! |--------|---------------------------|---------------------------------------------------|
//! | GET    | `/accounts?status=`       | The accounts ([`BankAccounts`]), as the page shows them |
//! | POST   | `/accounts`               | Open one (`{kind, name, account_type, credit_limit, owner}`) → `Done` |
//! | POST   | `/accounts/{id}/status`   | `{status}`: freeze / unfreeze / close (admins)     |
//! | POST   | `/accounts/{id}/reactivate` | Wake a dormant deposit (its owner, or admins)    |
//! | POST   | `/accounts/{id}/owner`    | `{owner}`: give it to someone else (admins)        |
//! | POST   | `/accounts/{id}/deposit`  | `{amount, text}`: a cash deposit (admins)          |
//! | POST   | `/accounts/{id}/charge`   | `{amount, text}`: a card charge (admins)           |
//! | POST   | `/accounts/{id}/product`  | `{version_id}`: move a deposit to other terms (admins) |
//! | GET    | `/accounts/{id}/certificate` | A certificate of deposit: what closing it now pays ([`CloseQuoteView`]) |
//! | POST   | `/accounts/{id}/certificate` | `{at_maturity, pay_out_to}`: what happens at maturity |
//! | POST   | `/accounts/{id}/certificate/close` | `{pay_to}`: close it early, into one of the owner's deposits |
//!
//! Opening a deposit also takes `product_id`, `opening_source` ("cash", ACC- or EXT-) and
//! `opening_amount`; the products to choose from come with the list. Products themselves
//! are in [`crate::products`].
//!
//! A refusal is a 400 saying why.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use common::{
    accounts::{Account, AccountFamily, AccountKind, AccountStatus},
    bank_identity::CURRENCY,
    broker::BrokerError,
    certificates::{AtMaturity, Certificate, EarlyClose, MaturityChoice},
    ledger::{CardCharge, CashDeposit},
    money::{format_amount, parse_amount},
    webapi::{ApiError, Done},
    webapp::{AppContext, PageError, capitalize},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::pages::{LIST_LIMIT, OpenForm, Row, grouped, parse_filter, parse_kind, refusal};
use crate::products::ProductRow;
use common::products::ProductStatus;

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/accounts", get(list).post(create))
        .route("/accounts/{id}/status", post(change_status))
        .route("/accounts/{id}/reactivate", post(reactivate))
        .route("/accounts/{id}/owner", post(change_owner))
        .route("/accounts/{id}/deposit", post(deposit))
        .route("/accounts/{id}/charge", post(charge))
        .route("/accounts/{id}/product", post(move_product))
        .route(
            "/accounts/{id}/certificate",
            get(certificate_quote).post(choose_at_maturity),
        )
        .route("/accounts/{id}/certificate/close", post(close_certificate))
}

/// `GET /accounts/api/accounts`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct BankAccounts {
    /// An admin: everyone's, with owners, and the admin's actions.
    pub admin: bool,
    pub filter: Option<String>,
    /// Newest first, at most `limit`; an admin's grouped by owner.
    pub rows: Vec<BankRow>,
    pub limit: i32,
    /// What every account here is in.
    pub currency: String,
    /// The products offered: what a deposit opens on (admins: with every version, to
    /// move a deposit to).
    pub products: Vec<ProductRow>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct BankRow {
    pub head: Option<AccountOwnerHeading>,
    pub id: String,
    pub account_ref: String,
    pub name: String,
    pub kind: String,
    /// "Routing" (a deposit) or "Expires" (a card).
    pub detail_label: String,
    pub detail: String,
    /// Always masked: "XXXXXX0007".
    pub number: String,
    /// A card's limit; "" for deposits.
    pub limit: String,
    /// What's in it, or owed on it.
    pub balance: String,
    /// A deposit with payments out on their way: what it may spend; else "".
    pub available: String,
    pub is_card: bool,
    pub currency: String,
    pub status: String,
    pub opened: String,
    pub owner: String,
    pub can_freeze: bool,
    pub can_unfreeze: bool,
    pub can_close: bool,
    /// A dormant deposit: its owner (or an admin) may wake it.
    pub can_reactivate: bool,
    /// A deposit's product and version, "Basic Checking v1"; else "".
    pub product: String,
    /// That version's terms in one line; else "".
    pub terms: String,
    /// That version's id; else "".
    pub version_id: String,
    /// Admins: a deposit not yet closed may move to other terms (not a certificate).
    pub can_move: bool,
    /// A certificate of deposit: its term, and what happens at maturity.
    pub cd: Option<CdRow>,
}

/// A certificate of deposit's term, for its row.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct CdRow {
    /// "2026-12-06", or "" until its opening deposit arrives.
    pub started: String,
    pub matures: String,
    /// What it held when the term began: "1,000.00", or "".
    pub principal: String,
    /// "renew" or "pay_out".
    pub at_maturity: String,
    /// The deposit it pays out to; else "".
    pub pay_out_to: String,
    /// "Renews for another term" or "Pays out to ACC-00001001".
    pub at_maturity_label: String,
    /// After a renewal: the last day it may close without a penalty; else "".
    pub grace_through: String,
    /// Still open: its owner (or an admin) may change the choice or close it early.
    pub can_change: bool,
}

impl CdRow {
    fn of(c: &Certificate, status: AccountStatus, currency: &str) -> Self {
        let date = |d: Option<chrono::NaiveDate>| d.map(|d| d.to_string()).unwrap_or_default();
        Self {
            started: date(c.started_on),
            matures: date(c.matures_on),
            principal: c
                .principal_minor
                .map(|m| format_amount(m, currency))
                .unwrap_or_default(),
            at_maturity: c.at_maturity.as_str().into(),
            pay_out_to: c.pay_out_to.clone().unwrap_or_default(),
            at_maturity_label: match (c.at_maturity, &c.pay_out_to) {
                (AtMaturity::PayOut, Some(to)) => format!("Pays out to {to}"),
                _ => "Renews for another term".into(),
            },
            grace_through: date(c.grace_ends.and_then(|g| g.pred_opt())),
            can_change: matches!(
                status,
                AccountStatus::Active | AccountStatus::PendingFunding
            ),
        }
    }
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct AccountOwnerHeading {
    pub owner: String,
    pub count: String,
    /// "Balance 12,000.00 USD · owed 300.00 USD".
    pub totals: String,
}

impl From<Row> for BankRow {
    fn from(r: Row) -> Self {
        let cd = r
            .certificate
            .as_ref()
            .map(|c| CdRow::of(c, r.status, &r.currency));
        Self {
            head: r.head.map(|h| AccountOwnerHeading {
                owner: h.owner,
                count: h.count,
                totals: h.totals,
            }),
            id: r.id.to_string(),
            account_ref: r.account_ref,
            name: r.name,
            kind: r.kind,
            detail_label: r.detail_label.into(),
            detail: r.detail,
            number: r.number,
            limit: r.limit,
            balance: r.balance,
            available: r.available,
            is_card: r.is_card,
            currency: r.currency,
            status: r.status.as_str().into(),
            opened: r.opened,
            owner: r.owner,
            can_freeze: r.can_freeze,
            can_unfreeze: r.can_unfreeze,
            can_close: r.can_close,
            can_reactivate: r.status == AccountStatus::Dormant,
            can_move: !r.version_id.is_empty()
                && r.status != AccountStatus::Closed
                && r.certificate.is_none(),
            cd,
            product: r.product,
            terms: r.terms,
            version_id: r.version_id,
        }
    }
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
}

async fn list(
    State(ctx): State<AppContext>,
    Query(q): Query<ListQuery>,
) -> Result<Json<BankAccounts>, ApiError> {
    let filter = parse_filter(q.status.as_deref())?;
    let accounts = ctx
        .broker
        .list_accounts(&[AccountFamily::Bank], filter, LIST_LIMIT)
        .await?;
    let admin = common::users::acting_is_admin();
    let rows = grouped(accounts, admin)
        .into_iter()
        .map(|(head, a)| {
            let mut r = Row::from(a);
            r.head = head;
            // Only admins freeze or close.
            if !admin {
                r.can_freeze = false;
                r.can_unfreeze = false;
                r.can_close = false;
            }
            let mut row = BankRow::from(r);
            row.can_move &= admin;
            row
        })
        .collect();
    let products = ctx
        .broker
        .list_products(Some(ProductStatus::Active))
        .await?
        .into_iter()
        .map(ProductRow::from)
        .collect();
    Ok(Json(BankAccounts {
        admin,
        filter: filter.map(|s| s.as_str().into()),
        rows,
        limit: LIST_LIMIT as i32,
        currency: CURRENCY.into(),
        products,
    }))
}

fn refused(msg: String) -> ApiError {
    PageError::BadRequest(capitalize(&msg)).into()
}

fn done(a: &Account, message: String) -> Json<Done> {
    Json(Done {
        message,
        id: a.id.to_string(),
    })
}

async fn create(
    State(ctx): State<AppContext>,
    Json(form): Json<OpenForm>,
) -> Result<Json<Done>, ApiError> {
    let kind = parse_kind(&form.kind)?;
    let new = form.to_new_account(kind).map_err(refused)?;
    new.clone().validate().map_err(refused)?;
    match ctx.broker.create_bank_account(&new).await {
        Ok(a) => Ok(done(&a, opened(&a))),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct StatusChange {
    status: String,
}

async fn change_status(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(body): Json<StatusChange>,
) -> Result<Json<Done>, ApiError> {
    let next: AccountStatus = body.status.parse().map_err(refused)?;
    match ctx
        .broker
        .change_account_status(AccountFamily::Bank, id, next)
        .await
    {
        Ok(a) => Ok(done(
            &a,
            format!("Account {} is now {next}.", a.account_ref),
        )),
        Err(BrokerError::Rejected(_)) => {
            let account = ctx.broker.get_account(AccountFamily::Bank, id).await?;
            Err(PageError::BadRequest(refusal(&account, next)).into())
        }
        Err(e) => Err(e.into()),
    }
}

/// `GET /accounts/api/accounts/{id}/certificate`: what closing it now would pay.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct CloseQuoteView {
    pub balance: String,
    /// Interest since the month end, paid in as it closes.
    pub accrued: String,
    pub penalty: String,
    /// What its owner gets.
    pub payout: String,
    /// Why there's no penalty, if there isn't one; else "".
    pub penalty_free: String,
    pub currency: String,
}

async fn certificate_quote(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> Result<Json<CloseQuoteView>, ApiError> {
    match ctx.broker.certificate_quote(id).await {
        Ok(q) => Ok(Json(CloseQuoteView {
            balance: format_amount(q.balance_minor, CURRENCY),
            accrued: format_amount(q.accrued_minor, CURRENCY),
            penalty: format_amount(q.penalty_minor, CURRENCY),
            payout: format_amount(q.payout_minor, CURRENCY),
            penalty_free: q.penalty_free.map(|w| capitalize(&w)).unwrap_or_default(),
            currency: CURRENCY.into(),
        })),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct ChoiceForm {
    #[serde(default)]
    at_maturity: String,
    #[serde(default)]
    pay_out_to: String,
}

async fn choose_at_maturity(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(form): Json<ChoiceForm>,
) -> Result<Json<Done>, ApiError> {
    let at_maturity: AtMaturity = form.at_maturity.trim().parse().map_err(refused)?;
    let to = form.pay_out_to.trim().to_ascii_uppercase();
    let choice = MaturityChoice {
        at_maturity,
        pay_out_to: (at_maturity == AtMaturity::PayOut && !to.is_empty()).then_some(to),
    };
    match ctx.broker.choose_at_maturity(id, &choice).await {
        Ok(a) => Ok(done(
            &a,
            match &choice.pay_out_to {
                Some(to) => format!("{} will pay out to {to} when it matures.", a.account_ref),
                None => format!("{} will renew when it matures.", a.account_ref),
            },
        )),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct CloseForm {
    #[serde(default)]
    pay_to: String,
}

async fn close_certificate(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(form): Json<CloseForm>,
) -> Result<Json<Done>, ApiError> {
    let close = EarlyClose {
        pay_to: form.pay_to.trim().to_ascii_uppercase(),
    };
    if close.pay_to.is_empty() {
        return Err(refused("choose the account it's paid into".into()));
    }
    match ctx.broker.close_certificate(id, &close).await {
        Ok(a) => Ok(done(
            &a,
            format!(
                "{} is closed: its money went to {}.",
                a.account_ref, close.pay_to
            ),
        )),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

async fn reactivate(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> Result<Json<Done>, ApiError> {
    match ctx.broker.reactivate_account(id).await {
        Ok(a) => Ok(done(
            &a,
            format!(
                "Account {} is active again: it can pay out as before.",
                a.account_ref
            ),
        )),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct OwnerChange {
    #[serde(default)]
    owner: String,
}

async fn change_owner(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(body): Json<OwnerChange>,
) -> Result<Json<Done>, ApiError> {
    match ctx
        .broker
        .change_account_owner(AccountFamily::Bank, id, body.owner.trim())
        .await
    {
        Ok(a) => Ok(done(
            &a,
            format!("Account {} now belongs to {}.", a.account_ref, a.owner),
        )),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct Posting {
    #[serde(default)]
    amount: String,
    /// A deposit's memo, or where a card purchase was made.
    #[serde(default)]
    text: String,
}

/// What a deposit or charge says, from the account as it now is.
fn posted(result: Result<Account, BrokerError>) -> Result<Json<Done>, ApiError> {
    match result {
        Ok(a) => {
            let message = match a.kind {
                AccountKind::CreditCard => format!(
                    "Charge posted: {} {} now owed on {}.",
                    format_amount(a.owed_minor().unwrap_or(0), &a.currency),
                    a.currency,
                    a.account_ref
                ),
                _ => format!(
                    "Deposit posted: {} now holds {} {}.",
                    a.account_ref,
                    format_amount(a.balance_minor.unwrap_or(0), &a.currency),
                    a.currency
                ),
            };
            Ok(done(&a, message))
        }
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

async fn deposit(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(body): Json<Posting>,
) -> Result<Json<Done>, ApiError> {
    let amount_minor =
        parse_amount(&body.amount, CURRENCY).map_err(|e| refused(format!("amount: {e}")))?;
    let deposit = CashDeposit {
        amount_minor,
        memo: body.text.trim().to_string(),
    };
    posted(ctx.broker.cash_deposit(id, &deposit).await)
}

async fn charge(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(body): Json<Posting>,
) -> Result<Json<Done>, ApiError> {
    let amount_minor =
        parse_amount(&body.amount, CURRENCY).map_err(|e| refused(format!("amount: {e}")))?;
    let charge = CardCharge {
        amount_minor,
        merchant: body.text.trim().to_string(),
    };
    posted(ctx.broker.card_charge(id, &charge).await)
}

/// What opening an account says: its product, and whether it waits for its money.
fn opened(a: &Account) -> String {
    let on = a
        .product
        .as_ref()
        .map(|p| format!(" on {} v{}", p.name, p.version))
        .unwrap_or_default();
    if a.status == AccountStatus::PendingFunding {
        format!(
            "Account {}{on} opened: it's pending funding until its opening deposit arrives.",
            a.account_ref
        )
    } else {
        format!("Account {}{on} opened.", a.account_ref)
    }
}

#[derive(Deserialize)]
struct ProductMove {
    #[serde(default)]
    version_id: String,
}

async fn move_product(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(body): Json<ProductMove>,
) -> Result<Json<Done>, ApiError> {
    let version_id: i64 = body
        .version_id
        .trim()
        .parse()
        .map_err(|_| refused("choose the terms to move it to".into()))?;
    match ctx.broker.move_deposit(id, version_id).await {
        Ok(a) => {
            let on = a
                .product
                .as_ref()
                .map(|p| format!("{} v{}", p.name, p.version))
                .unwrap_or_default();
            Ok(done(
                &a,
                format!("Account {} is now on {on}.", a.account_ref),
            ))
        }
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}
