//! Bill Payment's JSON API for the React frontend's My bills page (under
//! `/money/bill-payments/api`):
//!
//! | Method | Path                    | What                                                |
//! |--------|-------------------------|-----------------------------------------------------|
//! | GET    | `/bills?status=`        | The bills ([`Bills`]), as the page shows them        |
//! | POST   | `/bills`                | Add one (`{biller_id, nickname, customer_number, owner}`) → `Done` |
//! | POST   | `/bills/{id}/status`    | `{status}`: freeze / unfreeze / close (admins)       |
//! | POST   | `/bills/{id}/owner`     | `{owner}`: give it to someone else (admins)          |
//! | GET    | `/billers?q=`           | Search the directory ([`BillerHit`]s; a 400 says why, too short say) |
//! | GET    | `/billers/{id}`         | One biller, to add a bill with                       |
//!
//! The same rules and words as the form pages. The customer number goes in and is never
//! sent back: bills only have masked numbers.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use common::{
    accounts::{AccountFamily, AccountStatus, NewBillingAccount},
    billers::BillerList,
    broker::BrokerError,
    webapi::{ApiError, Done},
    webapp::{AppContext, PageError, capitalize},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::bills::{BillForm, BillerRow, LIST_LIMIT, Row, owner_field, parse_filter, refusal};

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/bills", get(list).post(create))
        .route("/bills/{id}/status", post(change_status))
        .route("/bills/{id}/owner", post(change_owner))
        .route("/billers", get(search))
        .route("/billers/{id}", get(biller))
}

/// `GET /money/bill-payments/api/bills`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Bills {
    /// An admin: everyone's, with owners, and the admin's actions.
    pub admin: bool,
    pub filter: Option<String>,
    /// Newest first, at most `limit`; an admin's grouped by owner.
    pub rows: Vec<BillRow>,
    pub limit: i32,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct BillRow {
    pub head: Option<Heading>,
    pub id: String,
    pub account_ref: String,
    pub nickname: String,
    pub biller: String,
    /// Always masked: "XXXX2345".
    pub number: String,
    pub status: String,
    pub opened: String,
    pub owner: String,
    pub can_freeze: bool,
    pub can_unfreeze: bool,
    pub can_close: bool,
}

/// An owner's heading in an admin's list.
#[derive(Debug, Serialize, TS)]
#[ts(export, rename = "BillOwnerHeading")]
pub struct Heading {
    pub owner: String,
    pub count: String,
    pub totals: String,
}

/// A biller in the directory, as a bill is added with it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct BillerHit {
    pub id: String,
    pub name: String,
    /// "Utility", "Credit card", ...
    pub category: String,
    /// Its mailing address, on one line.
    pub address: String,
    /// "Boise, ID".
    pub city: String,
    /// "electronically (ACH)" or "by check".
    pub paid_by: String,
}

impl From<Row> for BillRow {
    fn from(r: Row) -> Self {
        Self {
            head: r.head.map(|h| Heading {
                owner: h.owner,
                count: h.count,
                totals: h.totals,
            }),
            id: r.id.to_string(),
            account_ref: r.account_ref,
            nickname: r.name,
            biller: r.kind,
            number: r.number,
            status: r.status.as_str().into(),
            opened: r.opened,
            owner: r.owner,
            can_freeze: r.can_freeze,
            can_unfreeze: r.can_unfreeze,
            can_close: r.can_close,
        }
    }
}

impl From<BillerRow> for BillerHit {
    fn from(b: BillerRow) -> Self {
        Self {
            id: b.id.to_string(),
            name: b.name,
            category: b.category.into(),
            address: b.address,
            city: b.city,
            paid_by: b.paid_by.into(),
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
) -> Result<Json<Bills>, ApiError> {
    let filter = parse_filter(q.status.as_deref())?;
    let bills = ctx
        .broker
        .list_accounts(&[AccountFamily::Billing], filter, LIST_LIMIT)
        .await?;
    let admin = common::users::acting_is_admin();
    let rows: Vec<Row> = if admin {
        common::owner_groups::group(bills, "bill")
            .into_iter()
            .map(|(head, b)| Row {
                head,
                ..Row::new(b, admin)
            })
            .collect()
    } else {
        bills.into_iter().map(|b| Row::new(b, admin)).collect()
    };
    Ok(Json(Bills {
        admin,
        filter: filter.map(|s| s.as_str().into()),
        rows: rows.into_iter().map(BillRow::from).collect(),
        limit: LIST_LIMIT as i32,
    }))
}

fn refused(msg: String) -> ApiError {
    PageError::BadRequest(capitalize(&msg)).into()
}

async fn create(
    State(ctx): State<AppContext>,
    Json(form): Json<BillForm>,
) -> Result<Json<Done>, ApiError> {
    let new = NewBillingAccount {
        biller_id: form.biller_id,
        nickname: Some(form.nickname).filter(|n| !n.trim().is_empty()),
        customer_number: form.customer_number,
        owner: owner_field(&form.owner),
    };
    new.clone().validate().map_err(refused)?;
    match ctx.broker.create_billing_account(&new).await {
        Ok(a) => Ok(Json(Done {
            message: format!("Bill {} opened.", a.account_ref),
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
        .change_account_status(AccountFamily::Billing, id, next)
        .await
    {
        Ok(a) => Ok(Json(Done {
            message: format!("Bill {} is now {next}.", a.account_ref),
            id: id.to_string(),
        })),
        Err(BrokerError::Rejected(_)) => {
            let account = ctx.broker.get_account(AccountFamily::Billing, id).await?;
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
        .change_account_owner(AccountFamily::Billing, id, body.owner.trim())
        .await
    {
        Ok(a) => Ok(Json(Done {
            message: format!("Bill {} now belongs to {}.", a.account_ref, a.owner),
            id: id.to_string(),
        })),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

async fn search(
    State(ctx): State<AppContext>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Vec<BillerHit>>, ApiError> {
    match ctx
        .broker
        .list_billers(BillerList::Search(q.q.trim()))
        .await
    {
        Ok(found) => Ok(Json(
            found
                .into_iter()
                .map(|b| BillerHit::from(BillerRow::from(b)))
                .collect(),
        )),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

async fn biller(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> Result<Json<BillerHit>, ApiError> {
    let b = ctx.broker.get_biller(id).await?;
    Ok(Json(BillerRow::from(b).into()))
}
