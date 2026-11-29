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
    accounts::UsAccountType,
    accounts::{AccountFamily, AccountStatus, NewBillingAccount},
    billers::{BillerCategory, BillerChange, BillerList, BillerStatus, NewBiller},
    broker::BrokerError,
    webapi::{ApiError, Done},
    webapp::{AppContext, PageError, capitalize},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::bills::{
    BillForm, BillerForm, BillerRow, DirectoryView, LIST_LIMIT, Row, added, merged, owner_field,
    parse_filter, refusal, saved,
};

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/bills", get(list).post(create))
        .route("/bills/{id}/status", post(change_status))
        .route("/bills/{id}/owner", post(change_owner))
        .route("/billers", get(search).post(create_biller))
        .route("/billers/{id}", get(biller).post(change_biller))
        .route("/billers/{id}/clear", post(clear_biller))
        .route("/billers/{id}/merge", post(merge_biller))
        .route("/directory", get(directory))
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

// ---- The directory (the Billers page) ----

/// `GET /money/bill-payments/api/directory?q=&status=`: the Billers page.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Directory {
    pub admin: bool,
    /// What was searched for ("" for none).
    pub q: String,
    /// `rows` are a search's results (else, for admins, the whole directory or a tab of it).
    pub searched: bool,
    /// Admins: `rows` is the review list (private billers).
    pub reviewing: bool,
    /// Admins: the tab, "" (all), "review", "active" or "retired".
    pub status: String,
    pub rows: Vec<DirectoryBiller>,
    /// A user's own private billers, waiting for review.
    pub mine: Vec<DirectoryBiller>,
    pub categories: Vec<Choice>,
    pub account_types: Vec<Choice>,
}

/// One option of a select.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct DirectoryBiller {
    pub id: String,
    pub name: String,
    /// Its label: "Utility".
    pub category: String,
    /// Its value, for the edit form: "utility".
    pub category_value: String,
    /// The mailing address on one line.
    pub address: String,
    pub line1: String,
    pub line2: String,
    pub city: String,
    pub state: String,
    pub postal_code: String,
    pub paid_by: String,
    pub electronic: bool,
    pub retired: bool,
    /// Admins: "Routing 021000021 · Checking · XXXXXX0001" ("" without bank details).
    pub bank: String,
    /// Admins, private billers: who added it ("" when shared).
    pub added_by: String,
    /// Admins, private billers: the shared biller it likely copies.
    pub duplicate_of: Option<String>,
}

impl From<BillerRow> for DirectoryBiller {
    fn from(b: BillerRow) -> Self {
        let a = &b.raw.address;
        Self {
            id: b.id.to_string(),
            category_value: b.raw.category.as_str().into(),
            line1: a.line1.clone(),
            line2: a.line2.clone(),
            city: a.city.clone(),
            state: a.state.clone(),
            postal_code: a.postal_code.clone(),
            name: b.name,
            category: b.category.into(),
            address: b.address,
            paid_by: b.paid_by.into(),
            electronic: b.electronic,
            retired: b.retired,
            bank: b.bank,
            added_by: b.added_by,
            duplicate_of: b.duplicate_of.map(|d| d.to_string()),
        }
    }
}

#[derive(Deserialize)]
struct DirectoryQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    status: String,
}

async fn directory(
    State(ctx): State<AppContext>,
    Query(q): Query<DirectoryQuery>,
) -> Result<Json<Directory>, ApiError> {
    let admin = common::users::acting_is_admin();
    let view = DirectoryView::parse(Some(&q.status))?;
    let text = q.q.trim();
    let rows: Vec<BillerRow> = if !text.is_empty() {
        crate::bills::search(&ctx, text).await?.map_err(refused)?
    } else if admin {
        let list = match view {
            DirectoryView::All(status) => BillerList::All(status),
            DirectoryView::Review => BillerList::Review,
        };
        ctx.broker
            .list_billers(list)
            .await?
            .into_iter()
            .map(BillerRow::from)
            .collect()
    } else {
        Vec::new()
    };
    let mine = if admin {
        Vec::new()
    } else {
        ctx.broker.list_billers(BillerList::Mine).await?
    };
    Ok(Json(Directory {
        admin,
        q: text.into(),
        searched: !text.is_empty(),
        reviewing: admin && text.is_empty() && view == DirectoryView::Review,
        status: q.status,
        rows: rows.into_iter().map(DirectoryBiller::from).collect(),
        mine: mine
            .into_iter()
            .map(|b| BillerRow::from(b).into())
            .collect(),
        categories: BillerCategory::ALL
            .iter()
            .map(|c| Choice {
                value: c.as_str().into(),
                label: c.label().into(),
            })
            .collect(),
        account_types: UsAccountType::ALL
            .iter()
            .map(|t| Choice {
                value: t.as_str().into(),
                label: t.label().into(),
            })
            .collect(),
    }))
}

async fn create_biller(
    State(ctx): State<AppContext>,
    Json(form): Json<BillerForm>,
) -> Result<Json<Done>, ApiError> {
    let category = form
        .category
        .parse()
        .map_err(|_| refused("choose what kind of biller it is".into()))?;
    let new = NewBiller {
        name: form.name.clone(),
        category,
        address: form.address(),
        bank: form.bank().map_err(refused)?,
    };
    new.clone().normalized().map_err(refused)?;
    match ctx.broker.create_biller(&new).await {
        Ok(b) => Ok(Json(Done {
            message: added(&b),
            id: b.id.to_string(),
        })),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

/// A change to biller `id` refused: why, naming it, as the page does.
fn biller_refused(id: i64, msg: &str) -> ApiError {
    PageError::BadRequest(format!("Biller {id}: {}", capitalize(msg))).into()
}

async fn change(ctx: &AppContext, id: i64, change: BillerChange) -> Result<Json<Done>, ApiError> {
    match ctx.broker.change_biller(id, &change).await {
        Ok(b) => Ok(Json(Done {
            message: saved(&b),
            id: id.to_string(),
        })),
        Err(BrokerError::Rejected(msg)) => Err(biller_refused(id, &msg)),
        Err(e) => Err(e.into()),
    }
}

async fn change_biller(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(form): Json<BillerForm>,
) -> Result<Json<Done>, ApiError> {
    let category = form
        .category
        .parse()
        .map_err(|_| biller_refused(id, "choose what kind of biller it is"))?;
    let bank = form.bank().map_err(|m| biller_refused(id, &m))?;
    let status: Option<BillerStatus> = match form.status.as_str() {
        "" => None,
        s => Some(s.parse().map_err(|m: String| biller_refused(id, &m))?),
    };
    let c = BillerChange {
        name: Some(form.name.clone()),
        category: Some(category),
        address: Some(form.address()),
        bank,
        status,
    };
    change(&ctx, id, c).await
}

async fn clear_biller(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(form): Json<BillerForm>,
) -> Result<Json<Done>, ApiError> {
    let bank = form
        .bank()
        .map_err(|m| biller_refused(id, &m))?
        .ok_or_else(|| biller_refused(id, "type its routing and account number"))?;
    let c = BillerChange {
        name: None,
        category: None,
        address: None,
        bank: Some(bank),
        status: None,
    };
    change(&ctx, id, c).await
}

#[derive(Deserialize)]
struct Merge {
    #[serde(default)]
    into: String,
}

async fn merge_biller(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(body): Json<Merge>,
) -> Result<Json<Done>, ApiError> {
    let into: i64 =
        body.into.trim().parse().map_err(|_| {
            biller_refused(id, "give the number of the shared biller to merge it into")
        })?;
    match ctx.broker.merge_biller(id, into).await {
        Ok(b) => Ok(Json(Done {
            message: merged(&b),
            id: b.id.to_string(),
        })),
        Err(BrokerError::Rejected(msg)) => Err(biller_refused(id, &msg)),
        Err(e) => Err(e.into()),
    }
}
