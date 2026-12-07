//! Deposit products (`common::products`) for the React frontend's Products page
//! (`/accounts/products`), under `/accounts/api`:
//!
//! | Method | Path                       | What                                             |
//! |--------|----------------------------|--------------------------------------------------|
//! | GET    | `/products?status=`        | The catalog ([`Products`])                       |
//! | POST   | `/products`                | Add one: `{name, kind, …terms}` → `Done` (admins) |
//! | POST   | `/products/{id}/versions`  | New terms: `{…terms}` → `Done` (admins)          |
//! | POST   | `/products/{id}/status`    | `{status}`: retire it or offer it again (admins) |
//!
//! Terms come as the form's text: `apy` a percentage ("4.25"), amounts in dollars,
//! `withdrawals` a count or blank for no limit, and for a certificate of deposit
//! `term_months` and `penalty_days` (whole numbers; blank for the other kinds). The Broker checks them again, and decides
//! who may do what; a user sees the active products only.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use common::{
    bank_identity::CURRENCY,
    broker::BrokerError,
    money::{format_amount, parse_amount},
    products::{
        NewProduct, Product, ProductKind, ProductStatus, ProductTerms, ProductVersion, apy_label,
        term_label,
    },
    webapi::{ApiError, Done},
    webapp::{AppContext, PageError, capitalize},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/products", get(list).post(create))
        .route("/products/{id}/versions", post(add_version))
        .route("/products/{id}/status", post(change_status))
}

/// `GET /accounts/api/products`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Products {
    /// An admin: retired products too, every version, and the actions.
    pub admin: bool,
    pub filter: Option<String>,
    /// By name.
    pub rows: Vec<ProductRow>,
    pub currency: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ProductRow {
    pub id: String,
    pub name: String,
    /// "checking", "savings" or "certificate".
    pub kind: String,
    /// "Checking", "Savings" or "Certificate of deposit".
    pub kind_label: String,
    /// "active" or "retired".
    pub status: String,
    /// What new deposits get.
    pub current: VersionRow,
    /// Admins: every version, newest first.
    pub versions: Vec<VersionRow>,
}

/// One version's terms, formatted, and (for its form) as the numbers it was given.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct VersionRow {
    pub id: String,
    pub version: i32,
    /// "4.25%".
    pub apy: String,
    /// "5.00", or "" for none.
    pub monthly_fee: String,
    /// "1,500.00", or "" for no waiver.
    pub fee_waiver: String,
    /// "100.00", or "" for none.
    pub min_opening: String,
    /// "500.00", or "" for none.
    pub overdraft: String,
    /// "6", or "" for no limit.
    pub withdrawals: String,
    /// Certificates: "1 year"; else "".
    pub term: String,
    /// Certificates: "90 days' interest" (or "none"); else "".
    pub penalty: String,
    /// The terms in one line.
    pub summary: String,
    /// "2026-12-05 by alice".
    pub created: String,
    /// Admins: deposits not yet closed on it; else "".
    pub open_accounts: String,
    /// The terms as the version form takes them, to start a new version from.
    pub form: TermsForm,
}

/// The terms as the forms send them: text, as typed.
#[derive(Debug, Default, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct TermsForm {
    /// A percentage: "4.25".
    #[serde(default)]
    pub apy: String,
    #[serde(default)]
    pub monthly_fee: String,
    #[serde(default)]
    pub fee_waiver: String,
    #[serde(default)]
    pub min_opening: String,
    #[serde(default)]
    pub overdraft: String,
    /// A count, or blank for no limit.
    #[serde(default)]
    pub withdrawals: String,
    /// Certificates only: the term, in months.
    #[serde(default)]
    pub term_months: String,
    /// Certificates only: the early-close penalty, in days' interest.
    #[serde(default)]
    pub penalty_days: String,
}

fn amount_or_blank(m: i64) -> String {
    if m == 0 {
        String::new()
    } else {
        format_amount(m, CURRENCY)
    }
}

/// Amounts for a form field: plain digits, no thousands separators.
fn plain(m: i64) -> String {
    if m == 0 {
        String::new()
    } else {
        format!("{}.{:02}", m / 100, m % 100)
    }
}

impl TermsForm {
    fn of(t: &ProductTerms) -> Self {
        Self {
            apy: format!("{}.{:02}", t.apy_bps / 100, t.apy_bps % 100),
            monthly_fee: plain(t.monthly_fee_minor),
            fee_waiver: t.fee_waiver_balance_minor.map(plain).unwrap_or_default(),
            min_opening: plain(t.min_opening_minor),
            overdraft: plain(t.overdraft_limit_minor),
            withdrawals: t
                .monthly_withdrawal_limit
                .map(|n| n.to_string())
                .unwrap_or_default(),
            term_months: t.term_months.map(|n| n.to_string()).unwrap_or_default(),
            penalty_days: t.penalty_days.map(|n| n.to_string()).unwrap_or_default(),
        }
    }

    /// The terms these say, or what's wrong with them. Blank amounts are 0 (or none).
    pub fn terms(&self) -> Result<ProductTerms, String> {
        let money = |what: &str, v: &str| -> Result<i64, String> {
            let v = v.trim();
            if v.is_empty() {
                Ok(0)
            } else {
                parse_amount(v, CURRENCY).map_err(|e| format!("{what}: {e}"))
            }
        };
        // A percentage with two decimals is a number of basis points, read as cents are.
        let apy = self.apy.trim().trim_end_matches('%').trim();
        let apy_bps = if apy.is_empty() {
            0
        } else {
            let bps = parse_amount(apy, CURRENCY).map_err(|e| format!("APY: {e}"))?;
            i32::try_from(bps).map_err(|_| "APY is out of range".to_string())?
        };
        let waiver = money("fee waiver balance", &self.fee_waiver)?;
        let count = |what: &str, v: &str| -> Result<Option<i32>, String> {
            match v.trim() {
                "" => Ok(None),
                n => n
                    .parse::<i32>()
                    .map(Some)
                    .map_err(|_| format!("{what} must be a whole number")),
            }
        };
        let withdrawals = count("withdrawals a month", &self.withdrawals)?;
        Ok(ProductTerms {
            apy_bps,
            monthly_fee_minor: money("monthly fee", &self.monthly_fee)?,
            fee_waiver_balance_minor: (waiver != 0).then_some(waiver),
            min_opening_minor: money("minimum opening deposit", &self.min_opening)?,
            overdraft_limit_minor: money("overdraft limit", &self.overdraft)?,
            monthly_withdrawal_limit: withdrawals,
            term_months: count("the term (months)", &self.term_months)?,
            penalty_days: count("the early-close penalty (days)", &self.penalty_days)?,
        })
    }
}

impl From<ProductVersion> for VersionRow {
    fn from(v: ProductVersion) -> Self {
        let t = v.terms;
        Self {
            id: v.id.to_string(),
            version: v.version,
            apy: apy_label(t.apy_bps),
            monthly_fee: amount_or_blank(t.monthly_fee_minor),
            fee_waiver: t
                .fee_waiver_balance_minor
                .map(|w| format_amount(w, CURRENCY))
                .unwrap_or_default(),
            min_opening: amount_or_blank(t.min_opening_minor),
            overdraft: amount_or_blank(t.overdraft_limit_minor),
            withdrawals: t
                .monthly_withdrawal_limit
                .map(|n| n.to_string())
                .unwrap_or_default(),
            term: t.term_months.map(term_label).unwrap_or_default(),
            penalty: match t.penalty_days {
                None => String::new(),
                Some(0) => "none".into(),
                Some(1) => "1 day's interest".into(),
                Some(n) => format!("{n} days' interest"),
            },
            summary: t.summary(),
            created: format!("{} by {}", v.created_at.format("%Y-%m-%d"), v.created_by),
            open_accounts: v.open_accounts.map(|n| n.to_string()).unwrap_or_default(),
            form: TermsForm::of(&t),
        }
    }
}

impl From<Product> for ProductRow {
    fn from(p: Product) -> Self {
        Self {
            id: p.id.to_string(),
            name: p.name,
            kind: p.kind.as_str().into(),
            kind_label: p.kind.label().into(),
            status: p.status.as_str().into(),
            current: p.current.into(),
            versions: p.versions.into_iter().map(VersionRow::from).collect(),
        }
    }
}

fn refused(msg: String) -> ApiError {
    PageError::BadRequest(capitalize(&msg)).into()
}

fn answer(
    result: Result<Product, BrokerError>,
    said: impl Fn(&Product) -> String,
) -> Result<Json<Done>, ApiError> {
    match result {
        Ok(p) => Ok(Json(Done {
            message: said(&p),
            id: p.id.to_string(),
        })),
        Err(BrokerError::Rejected(msg)) => Err(refused(msg)),
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
}

async fn list(
    State(ctx): State<AppContext>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Products>, ApiError> {
    let filter: Option<ProductStatus> = match q.status.as_deref() {
        None | Some("") => None,
        Some(s) => Some(s.parse().map_err(refused)?),
    };
    let products = ctx.broker.list_products(filter).await?;
    Ok(Json(Products {
        admin: common::users::acting_is_admin(),
        filter: filter.map(|s| s.as_str().into()),
        rows: products.into_iter().map(ProductRow::from).collect(),
        currency: CURRENCY.into(),
    }))
}

#[derive(Deserialize)]
struct NewProductForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    kind: String,
    #[serde(flatten)]
    terms: TermsForm,
}

async fn create(
    State(ctx): State<AppContext>,
    Json(form): Json<NewProductForm>,
) -> Result<Json<Done>, ApiError> {
    let kind: ProductKind = form.kind.parse().map_err(refused)?;
    let new = NewProduct {
        name: form.name,
        kind,
        terms: form.terms.terms().map_err(refused)?,
    };
    new.validate().map_err(refused)?;
    answer(ctx.broker.create_product(&new).await, |p| {
        format!("{} added: {}.", p.name, p.current.terms.summary())
    })
}

async fn add_version(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(form): Json<TermsForm>,
) -> Result<Json<Done>, ApiError> {
    let terms = form.terms().map_err(refused)?;
    answer(ctx.broker.add_product_version(id, terms).await, |p| {
        format!(
            "{} v{} added: new deposits get it; those already open keep theirs.",
            p.name, p.current.version
        )
    })
}

#[derive(Deserialize)]
struct StatusChange {
    #[serde(default)]
    status: String,
}

async fn change_status(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(body): Json<StatusChange>,
) -> Result<Json<Done>, ApiError> {
    let next: ProductStatus = body.status.parse().map_err(refused)?;
    answer(
        ctx.broker.change_product_status(id, next).await,
        |p| match p.status {
            ProductStatus::Retired => format!(
                "{} is retired: no new deposits open on it; those on it keep it.",
                p.name
            ),
            ProductStatus::Active => format!("{} is offered again.", p.name),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(apy: &str, withdrawals: &str) -> TermsForm {
        TermsForm {
            apy: apy.into(),
            monthly_fee: "5".into(),
            fee_waiver: "1,500.00".into(),
            min_opening: "100".into(),
            overdraft: "".into(),
            withdrawals: withdrawals.into(),
            ..TermsForm::default()
        }
    }

    #[test]
    fn reads_the_form() {
        let t = form("4.25%", "6").terms().unwrap();
        assert_eq!(t.apy_bps, 425);
        assert_eq!(t.monthly_fee_minor, 500);
        assert_eq!(t.fee_waiver_balance_minor, Some(150_000));
        assert_eq!(t.min_opening_minor, 10_000);
        assert_eq!(t.overdraft_limit_minor, 0);
        assert_eq!(t.monthly_withdrawal_limit, Some(6));
        assert_eq!(form("", "").terms().unwrap().apy_bps, 0);
        assert_eq!(form("0.5", "").terms().unwrap().apy_bps, 50);
        assert_eq!(form("", "").terms().unwrap().monthly_withdrawal_limit, None);
        assert!(form("abc", "").terms().is_err());
        assert!(form("1", "six").terms().is_err());
    }

    #[test]
    fn reads_a_certificate() {
        let f = TermsForm {
            apy: "4.50".into(),
            min_opening: "1000".into(),
            term_months: " 12 ".into(),
            penalty_days: "90".into(),
            ..TermsForm::default()
        };
        let t = f.terms().unwrap();
        assert_eq!((t.term_months, t.penalty_days), (Some(12), Some(90)));
        assert!(t.validate(ProductKind::Certificate).is_ok());
        assert_eq!(TermsForm::of(&t).terms().unwrap(), t);
        let row = VersionRow::from(ProductVersion {
            id: 1,
            product_id: 1,
            version: 1,
            terms: t,
            created_by: "alice".into(),
            created_at: chrono::DateTime::from_timestamp(0, 0).unwrap(),
            open_accounts: None,
        });
        assert_eq!(
            (row.term.as_str(), row.penalty.as_str()),
            ("1 year", "90 days' interest")
        );
        let bad = TermsForm {
            term_months: "a year".into(),
            ..f
        };
        assert!(bad.terms().is_err());
    }

    #[test]
    fn a_version_reads_back_as_its_form() {
        let t = form("4.25", "6").terms().unwrap();
        assert_eq!(TermsForm::of(&t).terms().unwrap(), t);
    }
}
