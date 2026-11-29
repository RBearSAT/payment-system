//! The External accounts JSON API, for the React frontend (under `/money/accounts/api`):
//!
//! | Method | Path                     | What                                               |
//! |--------|--------------------------|----------------------------------------------------|
//! | GET    | `/accounts?status=`      | The list ([`Funding`]), as the page shows it        |
//! | POST   | `/accounts`              | Open one (the form's fields, as JSON) → [`Done`]    |
//! | POST   | `/accounts/{id}/status`  | `{status}`: freeze / unfreeze / close (admins)      |
//! | POST   | `/accounts/{id}/owner`   | `{owner}`: give it to someone else (admins)         |
//!
//! The same rules as the form pages, and the same words when something's refused (a 400
//! `bad_request` whose message says why). The account number or IBAN goes in and is
//! never sent back: the list only has masked numbers.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use common::{
    accounts::{AccountFamily, AccountStatus, WIRE_CURRENCIES},
    bank_identity::BankIdentity,
    broker::BrokerError,
    webapi::{ApiError, Done},
    webapp::{AppContext, PageError, capitalize},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::pages::{FormKind, LIST_LIMIT, OpenForm, Row, parse_filter, refusal, rows};

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/accounts", get(list).post(create))
        .route("/accounts/{id}/status", post(change_status))
        .route("/accounts/{id}/owner", post(change_owner))
}

/// `GET /money/accounts/api/accounts`: the funding accounts the person may see.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Funding {
    /// An admin: everyone's, with owners, and the admin's actions.
    pub admin: bool,
    /// The status tab: "active", "frozen", "closed", or none for all.
    pub filter: Option<String>,
    /// Newest first, at most `limit`; an admin's grouped by owner.
    pub rows: Vec<FundingRow>,
    pub limit: i32,
    /// What an "Other country" account may be in (paid by wire).
    pub wire_currencies: Vec<String>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct FundingRow {
    /// Admins: the owner's heading, on their first row.
    pub head: Option<OwnerHeading>,
    pub id: String,
    pub account_ref: String,
    pub name: String,
    pub kind: String,
    /// Routing number, sort code or BIC, in full ("" for none).
    pub bank_code: String,
    /// "Routing", "Sort code", "BIC" or "".
    pub bank_code_label: String,
    /// Always masked: "XXXXX6789".
    pub number: String,
    pub currency: String,
    /// "active", "frozen" or "closed".
    pub status: String,
    /// "2026-11-29".
    pub opened: String,
    pub owner: String,
    pub can_freeze: bool,
    pub can_unfreeze: bool,
    pub can_close: bool,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct OwnerHeading {
    pub owner: String,
    /// "3 accounts".
    pub count: String,
    pub totals: String,
}

impl From<Row> for FundingRow {
    fn from(r: Row) -> Self {
        Self {
            head: r.head.map(|h| OwnerHeading {
                owner: h.owner,
                count: h.count,
                totals: h.totals,
            }),
            id: r.id.to_string(),
            account_ref: r.account_ref,
            name: r.name,
            kind: r.kind,
            bank_code: r.bank_code,
            bank_code_label: r.bank_code_label.into(),
            number: r.number,
            currency: r.currency,
            status: r.status.as_str().into(),
            opened: r.opened,
            owner: r.owner,
            can_freeze: r.can_freeze,
            can_unfreeze: r.can_unfreeze,
            can_close: r.can_close,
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
) -> Result<Json<Funding>, ApiError> {
    let filter = parse_filter(q.status.as_deref())?;
    let accounts = ctx
        .broker
        .list_accounts(&[AccountFamily::External], filter, LIST_LIMIT)
        .await?;
    let admin = common::users::acting_is_admin();
    Ok(Json(Funding {
        admin,
        filter: filter.map(|s| s.as_str().into()),
        rows: rows(accounts, admin)
            .into_iter()
            .map(FundingRow::from)
            .collect(),
        limit: LIST_LIMIT as i32,
        wire_currencies: WIRE_CURRENCIES.iter().map(|c| c.to_string()).collect(),
    }))
}

fn refused(msg: String) -> ApiError {
    PageError::BadRequest(capitalize(&msg)).into()
}

async fn create(
    State(ctx): State<AppContext>,
    Json(form): Json<OpenForm>,
) -> Result<Json<Done>, ApiError> {
    let kind: FormKind = form.kind.parse().map_err(refused)?;
    let new = form.to_new_account(kind).map_err(refused)?;
    // Same rules as the Broker, so most mistakes are caught before anything is sent.
    let bank = BankIdentity::from_env().unwrap_or_default();
    new.clone().validate(&bank).map_err(refused)?;
    match ctx.broker.create_external_account(&new).await {
        Ok(a) => Ok(Json(Done {
            message: format!("Account {} opened.", a.account_ref),
            id: a.id.to_string(),
        })),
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
        .change_account_status(AccountFamily::External, id, next)
        .await
    {
        Ok(a) => Ok(Json(Done {
            message: format!("Account {} is now {next}.", a.account_ref),
            id: id.to_string(),
        })),
        // E.g. it was closed in the meantime: say why, as the page does.
        Err(BrokerError::Rejected(_)) => {
            let account = ctx.broker.get_account(AccountFamily::External, id).await?;
            Err(PageError::BadRequest(refusal(&account, next).text).into())
        }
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
        .change_account_owner(AccountFamily::External, id, body.owner.trim())
        .await
    {
        Ok(a) => Ok(Json(Done {
            message: format!("Account {} now belongs to {}.", a.account_ref, a.owner),
            id: id.to_string(),
        })),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}
