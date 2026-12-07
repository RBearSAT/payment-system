//! Monthly statements (`common::statements`), as the React frontend's statement page
//! draws them and as a PDF (`statement_pdf.rs`), under `/accounts/api`:
//!
//! | Method | Path                                    | What                                        |
//! |--------|-----------------------------------------|---------------------------------------------|
//! | GET    | `/accounts/{id}/statements`             | Its months, newest first ([`MonthList`])    |
//! | GET    | `/accounts/{id}/statements/{month}`     | One month, formatted ([`MonthView`])        |
//! | GET    | `/accounts/{id}/statements/{month}/pdf` | The same month as a PDF (a download)        |
//!
//! The Broker decides who may see what (the account's owner, or an admin). The page and
//! the PDF are built from the same [`MonthView`], so they always say the same thing.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::NaiveDate;
use common::{
    accounts::AccountKind,
    broker::BrokerError,
    dates,
    money::format_amount,
    products::apy_label,
    statements::{MonthlyStatement, StatementMonth, parse_month},
    webapi::ApiError,
    webapp::{AppContext, PageError, capitalize},
};
use serde::Serialize;
use ts_rs::TS;

use crate::statement_pdf;

/// The bank's name and motto, on every statement.
pub const BANK_NAME: &str = "Mock National Bank";
pub const BANK_MOTTO: &str = "Trusted since never";

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/accounts/{id}/statements", get(list))
        .route("/accounts/{id}/statements/{month}", get(one))
        .route("/accounts/{id}/statements/{month}/pdf", get(pdf))
}

/// `GET /accounts/api/accounts/{id}/statements`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct MonthList {
    pub account_ref: String,
    pub name: String,
    /// Newest first.
    pub months: Vec<MonthLink>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct MonthLink {
    /// "2026-11".
    pub month: String,
    /// "November 2026".
    pub label: String,
    pub is_final: bool,
}

/// One month's statement, formatted: the page and the PDF both draw this.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct MonthView {
    pub bank: String,
    pub motto: String,
    pub account_ref: String,
    pub name: String,
    /// "Checking deposit", "Credit card".
    pub kind: String,
    /// Always masked.
    pub number: String,
    pub currency: String,
    /// "Basic Checking v1: 0.50% APY · no monthly fee"; "" for a card.
    pub product: String,
    pub is_card: bool,
    /// "2026-11".
    pub month: String,
    /// "November 2026".
    pub label: String,
    /// "November 1 to November 30, 2026".
    pub period: String,
    pub is_final: bool,
    /// "Final statement", or "Month to date, through December 5, 2026: not final".
    pub status: String,
    /// The totals, in order: opening, in, out, closing (a card: owed at start, charges,
    /// payments, owed at end).
    pub summary: Vec<SummaryRow>,
    /// A deposit: what its days earned, and its fee. Empty for a card.
    pub notes: Vec<String>,
    /// Oldest first.
    pub lines: Vec<LineView>,
    /// Only the first lines are listed (the totals count them all).
    pub truncated: bool,
    /// "2026-12-05": when this was put together.
    pub generated: String,
    /// "MNB-ACC-00000012-2026-11.pdf".
    pub pdf_name: String,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SummaryRow {
    pub label: String,
    /// "1,234.56".
    pub amount: String,
    /// The bottom line (closing balance / owed at end).
    pub total: bool,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct LineView {
    /// "Nov 03".
    pub date: String,
    pub what: String,
    pub instruction_id: Option<String>,
    /// A deposit: in "12.50" / out "-12.50". A card: a charge "12.50" / a payment "-12.50".
    pub amount: String,
    /// Money in (a deposit) or a payment (a card).
    pub is_credit: bool,
    /// The balance (a card: what's owed) after it.
    pub balance: String,
}

fn month_label(d: NaiveDate) -> String {
    d.format("%B %Y").to_string()
}

fn long_date(d: NaiveDate) -> String {
    d.format("%B %-d, %Y").to_string()
}

fn month_link(m: &StatementMonth) -> MonthLink {
    MonthLink {
        month: m.month.clone(),
        label: month_label(m.first_day),
        is_final: m.is_final,
    }
}

impl MonthView {
    pub fn new(s: MonthlyStatement, today: NaiveDate) -> Self {
        let a = &s.account;
        let cur = a.currency.as_str();
        let money = |m: i64| format_amount(m, cur);
        let card = a.kind == AccountKind::CreditCard;
        let p = &s.period;
        let summary = if card {
            vec![
                SummaryRow {
                    label: "Owed at the start".into(),
                    amount: money(-s.opening_balance_minor),
                    total: false,
                },
                SummaryRow {
                    label: "Purchases and charges".into(),
                    amount: money(s.debits_minor),
                    total: false,
                },
                SummaryRow {
                    label: "Payments and credits".into(),
                    amount: money(-s.credits_minor),
                    total: false,
                },
                SummaryRow {
                    label: "Owed at the end".into(),
                    amount: money(-s.closing_balance_minor),
                    total: true,
                },
            ]
        } else {
            vec![
                SummaryRow {
                    label: "Opening balance".into(),
                    amount: money(s.opening_balance_minor),
                    total: false,
                },
                SummaryRow {
                    label: "Money in".into(),
                    amount: money(s.credits_minor),
                    total: false,
                },
                SummaryRow {
                    label: "Money out".into(),
                    amount: money(-s.debits_minor),
                    total: false,
                },
                SummaryRow {
                    label: "Closing balance".into(),
                    amount: money(s.closing_balance_minor),
                    total: true,
                },
            ]
        };
        let mut notes = Vec::new();
        if !card {
            let apy = a.product.as_ref().map(|p| p.terms.apy_bps).unwrap_or(0);
            match &s.daily {
                Some(d) => notes.push(format!(
                    "Interest: {} earned over {} day{} at {} APY, on an average daily balance of {} (lowest {}){}.",
                    money(d.interest_earned_minor),
                    d.days,
                    if d.days == 1 { "" } else { "s" },
                    apy_label(apy),
                    money(d.average_minor),
                    money(d.lowest_minor),
                    if p.is_final {
                        format!("; {} paid on {}", money(s.interest_paid_minor), long_date(p.last_day))
                    } else {
                        ", paid on the month's last day".into()
                    }
                )),
                None => notes.push("Interest: no day of this month has been closed yet.".into()),
            }
            let fee = a.product.as_ref().map(|p| &p.terms);
            if let Some(t) = fee.filter(|t| t.monthly_fee_minor > 0) {
                let opened_that_month = dates::eastern_date(a.created_at) >= p.first_day;
                notes.push(if s.fees_minor > 0 {
                    format!("Monthly fee: {} charged.", money(s.fees_minor))
                } else if !p.is_final {
                    format!(
                        "Monthly fee: {} on the month's last day, unless the balance stays at or above {} every day.",
                        money(t.monthly_fee_minor),
                        money(t.fee_waiver_balance_minor.unwrap_or(0))
                    )
                } else if opened_that_month {
                    "Monthly fee: none in the month the account opened.".into()
                } else {
                    format!(
                        "Monthly fee: waived, as the balance stayed at or above {} every day.",
                        money(t.fee_waiver_balance_minor.unwrap_or(0))
                    )
                });
            }
        }
        let lines = s
            .lines
            .iter()
            .map(|l| {
                let (amount, balance) = if card {
                    (-l.amount_minor, (-l.balance_after_minor).max(0))
                } else {
                    (l.amount_minor, l.balance_after_minor)
                };
                LineView {
                    date: dates::eastern_date(l.at).format("%b %d").to_string(),
                    what: l.describe(),
                    instruction_id: l.instruction_id.map(|i| i.to_string()),
                    amount: format_amount(amount, &l.currency),
                    is_credit: l.amount_minor > 0,
                    balance: format_amount(balance, &l.currency),
                }
            })
            .collect();
        Self {
            bank: BANK_NAME.into(),
            motto: BANK_MOTTO.into(),
            account_ref: a.account_ref.clone(),
            name: a.name.clone(),
            kind: a.kind_label(),
            number: a.number_display(),
            currency: a.currency.clone(),
            product: a
                .product
                .as_ref()
                .map(|p| format!("{} v{}: {}", p.name, p.version, p.terms.summary()))
                .unwrap_or_default(),
            is_card: card,
            month: p.month.clone(),
            label: month_label(p.first_day),
            period: format!(
                "{} to {}",
                p.first_day.format("%B %-d"),
                long_date(p.last_day)
            ),
            is_final: p.is_final,
            status: if p.is_final {
                "Final statement".into()
            } else {
                format!(
                    "Month to date, through {}: not final",
                    long_date(today.min(p.last_day))
                )
            },
            summary,
            notes,
            lines,
            truncated: s.truncated,
            generated: today.to_string(),
            pdf_name: format!("MNB-{}-{}.pdf", a.account_ref, p.month),
        }
    }
}

fn refused(e: BrokerError) -> ApiError {
    match e {
        BrokerError::Rejected(msg) => PageError::BadRequest(capitalize(&msg)).into(),
        e => e.into(),
    }
}

/// A month as the URL gives it: "YYYY-MM", nothing else.
fn checked_month(month: &str) -> Result<&str, ApiError> {
    parse_month(month).map(|_| month).ok_or_else(|| {
        PageError::BadRequest("A month is written YYYY-MM, as 2026-11.".into()).into()
    })
}

async fn list(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> Result<Json<MonthList>, ApiError> {
    let account = ctx
        .broker
        .get_account(common::accounts::AccountFamily::Bank, id)
        .await?;
    let months = ctx.broker.statement_months(id).await.map_err(refused)?;
    Ok(Json(MonthList {
        account_ref: account.account_ref,
        name: account.name,
        months: months.months.iter().map(month_link).collect(),
    }))
}

async fn load(ctx: &AppContext, id: i64, month: &str) -> Result<MonthView, ApiError> {
    let month = checked_month(month)?;
    let s = ctx
        .broker
        .monthly_statement(id, month)
        .await
        .map_err(refused)?;
    Ok(MonthView::new(s, dates::today()))
}

async fn one(
    State(ctx): State<AppContext>,
    Path((id, month)): Path<(i64, String)>,
) -> Result<Json<MonthView>, ApiError> {
    Ok(Json(load(&ctx, id, &month).await?))
}

async fn pdf(
    State(ctx): State<AppContext>,
    Path((id, month)): Path<(i64, String)>,
) -> Result<Response, ApiError> {
    let view = load(&ctx, id, &month).await?;
    let bytes = statement_pdf::render(&view);
    // The name is built from the account's reference and a checked month: safe in a header.
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{}\"", view.pdf_name))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=\"statement.pdf\""));
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/pdf"),
            ),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        bytes,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    use chrono::{TimeZone, Utc};
    use common::{
        accounts::{Account, AccountDetails, AccountStatus},
        ledger::StatementLine,
        products::{AccountProduct, ProductTerms},
        statements::DailyBalances,
    };

    fn day(m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, m, d).unwrap()
    }

    fn account(kind: AccountKind, fee_minor: i64, opened: NaiveDate) -> Account {
        let at = Utc.from_utc_datetime(&opened.and_hms_opt(17, 0, 0).unwrap());
        Account {
            id: 12,
            account_ref: "ACC-00000012".into(),
            name: "Alice checking".into(),
            currency: "USD".into(),
            status: AccountStatus::Active,
            kind,
            details: AccountDetails {
                number_masked: "XXXXXX0007".into(),
                ..AccountDetails::default()
            },
            owner: "alice".into(),
            created_at: at,
            updated_at: at,
            balance_minor: None,
            held_minor: None,
            certificate: None,
            product: (kind == AccountKind::Deposit).then(|| AccountProduct {
                product_id: 1,
                name: "Basic Checking".into(),
                kind: common::products::ProductKind::Checking,
                version_id: 1,
                version: 1,
                terms: ProductTerms {
                    apy_bps: 50,
                    monthly_fee_minor: fee_minor,
                    fee_waiver_balance_minor: (fee_minor > 0).then_some(150_000),
                    min_opening_minor: 0,
                    overdraft_limit_minor: 0,
                    monthly_withdrawal_limit: None,
                    term_months: None,
                    penalty_days: None,
                },
            }),
        }
    }

    fn line(at: NaiveDate, kind: &str, amount: i64, after: i64) -> StatementLine {
        StatementLine {
            entry_id: 1,
            at: Utc.from_utc_datetime(&at.and_hms_opt(17, 0, 0).unwrap()),
            kind: kind.into(),
            instruction_id: None,
            memo: String::new(),
            currency: "USD".into(),
            amount_minor: amount,
            balance_after_minor: after,
        }
    }

    fn statement(account: Account, is_final: bool) -> MonthlyStatement {
        MonthlyStatement {
            account,
            period: StatementMonth {
                month: "2026-11".into(),
                first_day: day(11, 1),
                last_day: day(11, 30),
                is_final,
            },
            opening_balance_minor: 1_000,
            closing_balance_minor: 1_250,
            credits_minor: 500,
            debits_minor: 250,
            interest_paid_minor: 0,
            fees_minor: 0,
            daily: None,
            lines: vec![
                line(day(11, 3), "cash_deposit", 500, 1_500),
                line(day(11, 9), "settled", -250, 1_250),
            ],
            truncated: false,
        }
    }

    fn summary(v: &MonthView) -> Vec<(&str, &str, bool)> {
        v.summary
            .iter()
            .map(|r| (r.label.as_str(), r.amount.as_str(), r.total))
            .collect()
    }

    #[test]
    fn a_final_deposit_month() {
        let mut s = statement(account(AccountKind::Deposit, 500, day(10, 2)), true);
        s.interest_paid_minor = 3;
        s.daily = Some(DailyBalances {
            days: 30,
            lowest_minor: 1_000,
            average_minor: 1_200,
            interest_earned_minor: 3,
        });
        let v = MonthView::new(s, day(12, 5));
        assert_eq!(v.label, "November 2026");
        assert_eq!(v.period, "November 1 to November 30, 2026");
        assert_eq!(v.status, "Final statement");
        assert_eq!(v.pdf_name, "MNB-ACC-00000012-2026-11.pdf");
        assert_eq!(v.bank, "Mock National Bank");
        assert_eq!(
            summary(&v),
            [
                ("Opening balance", "10.00", false),
                ("Money in", "5.00", false),
                ("Money out", "-2.50", false),
                ("Closing balance", "12.50", true),
            ]
        );
        assert_eq!(
            v.notes,
            [
                "Interest: 0.03 earned over 30 days at 0.50% APY, on an average daily balance of 12.00 (lowest 10.00); 0.03 paid on November 30, 2026.",
                "Monthly fee: waived, as the balance stayed at or above 1,500.00 every day.",
            ]
        );
        let lines: Vec<_> = v
            .lines
            .iter()
            .map(|l| {
                (
                    l.date.as_str(),
                    l.amount.as_str(),
                    l.is_credit,
                    l.balance.as_str(),
                )
            })
            .collect();
        assert_eq!(
            lines,
            [
                ("Nov 03", "5.00", true, "15.00"),
                ("Nov 09", "-2.50", false, "12.50")
            ]
        );
    }

    #[test]
    fn the_fee_note_says_why() {
        // Charged.
        let mut s = statement(account(AccountKind::Deposit, 500, day(10, 2)), true);
        s.fees_minor = 500;
        assert_eq!(
            MonthView::new(s, day(12, 5)).notes[1],
            "Monthly fee: 5.00 charged."
        );
        // Opened that month: none.
        let s = statement(account(AccountKind::Deposit, 500, day(11, 10)), true);
        assert_eq!(
            MonthView::new(s, day(12, 5)).notes[1],
            "Monthly fee: none in the month the account opened."
        );
        // Not final yet: what will happen, and no interest closed yet.
        let s = statement(account(AccountKind::Deposit, 500, day(10, 2)), false);
        let v = MonthView::new(s, day(11, 20));
        assert_eq!(
            v.status,
            "Month to date, through November 20, 2026: not final"
        );
        assert_eq!(
            v.notes,
            [
                "Interest: no day of this month has been closed yet.",
                "Monthly fee: 5.00 on the month's last day, unless the balance stays at or above 1,500.00 every day.",
            ]
        );
        // No fee on the product: no fee note.
        let s = statement(account(AccountKind::Deposit, 0, day(10, 2)), true);
        assert_eq!(MonthView::new(s, day(12, 5)).notes.len(), 1);
    }

    #[test]
    fn a_card_month_says_whats_owed() {
        let mut s = statement(account(AccountKind::CreditCard, 0, day(10, 2)), true);
        // Owed 10.00 at the start; charged 40.00; paid 20.00: owed 30.00.
        s.opening_balance_minor = -1_000;
        s.debits_minor = 4_000;
        s.credits_minor = 2_000;
        s.closing_balance_minor = -3_000;
        s.lines = vec![
            line(day(11, 3), "card_charge", -4_000, -5_000),
            line(day(11, 9), "settled", 2_000, -3_000),
        ];
        let v = MonthView::new(s, day(12, 5));
        assert!(v.is_card);
        assert!(v.notes.is_empty());
        assert_eq!(v.product, "");
        assert_eq!(
            summary(&v),
            [
                ("Owed at the start", "10.00", false),
                ("Purchases and charges", "40.00", false),
                ("Payments and credits", "-20.00", false),
                ("Owed at the end", "30.00", true),
            ]
        );
        let lines: Vec<_> = v
            .lines
            .iter()
            .map(|l| (l.amount.as_str(), l.is_credit, l.balance.as_str()))
            .collect();
        assert_eq!(
            lines,
            [("40.00", false, "50.00"), ("-20.00", true, "30.00")]
        );
    }

    #[test]
    fn months_from_the_url() {
        assert!(checked_month("2026-11").is_ok());
        for bad in ["2026-13", "../x", "2026-11/../../", "", "2026-1"] {
            assert!(checked_month(bad).is_err(), "{bad}");
        }
    }
}
