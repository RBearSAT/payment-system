//! Ledger: the Bank's own books (`common::gl`), for admins, under `/money/api`. The
//! React frontend draws them at `/money/ledger`.
//!
//! | Method | Path                 | What                                                  |
//! |--------|----------------------|-------------------------------------------------------|
//! | GET    | `/ledger`            | The trial balance ([`LedgerView`]), `?as_of=YYYY-MM-DD` |
//! | GET    | `/ledger/lines`      | A GL account's lines ([`LinesView`])                   |
//! | GET    | `/ledger/customers`  | The deposits or cards behind a row ([`CustomersView`]) |
//!
//! A negative balance in the ledger is a debit, a positive one a credit (see `common::gl`);
//! the pages show each in its own column, as a trial balance does.

use axum::{
    Json, Router,
    extract::{Query, State},
    routing::get,
};
use chrono::NaiveDate;
use common::{
    broker::BrokerError,
    dates,
    gl::{self, CARDS, DEPOSITS, gl_label, valid_gl_account},
    money::format_amount,
    webapi::ApiError,
    webapp::{AppContext, PageError, capitalize},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Under `/money/api`.
pub fn api_routes() -> Router<AppContext> {
    Router::new()
        .route("/ledger", get(trial_balance))
        .route("/ledger/lines", get(lines))
        .route("/ledger/customers", get(customers))
}

/// Lines on one page of an account's lines.
pub const PAGE: i64 = 50;

/// `GET /money/api/ledger`: the trial balance.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct LedgerView {
    /// "2026-11-30", or "" for now.
    pub as_of: String,
    /// "Now", or "End of November 30, 2026".
    pub as_of_label: String,
    /// The last day that may be picked: yesterday.
    pub latest_day: String,
    /// For a past day: whether the Bank has closed it (its interest is in). Always true
    /// for now.
    pub day_closed: bool,
    pub blocks: Vec<BlockView>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct BlockView {
    pub currency: String,
    pub rows: Vec<TrialRowView>,
    /// "12,345.67".
    pub total_debit: String,
    pub total_credit: String,
    /// The debits equal the credits.
    pub balanced: bool,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct TrialRowView {
    /// "GL:cash", "deposits" or "cards".
    pub account: String,
    /// "Cash", "Customer deposits".
    pub label: String,
    /// The customers' rows open a list of their accounts; a GL account opens its lines.
    pub is_customers: bool,
    pub accounts: String,
    pub lines: String,
    /// One of the two is "", the other the amount (both "" at zero).
    pub debit: String,
    pub credit: String,
}

/// `GET /money/api/ledger/lines?account=GL:…`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct LinesView {
    pub account: String,
    pub label: String,
    pub from: String,
    pub to: String,
    /// Its balance at the end of `to` (or now), each currency: "1,234.56 USD debit".
    pub balances: Vec<String>,
    pub rows: Vec<LineRow>,
    /// The `before` for the next (older) page, or none.
    pub next_before: Option<String>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct LineRow {
    pub line_id: String,
    pub entry_id: String,
    /// UTC: "2026-11-30 23:59:59".
    pub at: String,
    /// "Interest", "Settled", ….
    pub kind: String,
    pub memo: String,
    pub instruction_id: Option<String>,
    pub currency: String,
    pub debit: String,
    pub credit: String,
    /// The entry's other accounts.
    pub others: Vec<OtherAccount>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct OtherAccount {
    /// "GL:cash" or "ACC-00000012".
    pub account: String,
    pub label: String,
    /// A GL account (it has lines here); otherwise a customer's.
    pub is_gl: bool,
}

/// `GET /money/api/ledger/customers?kind=deposits|cards`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct CustomersView {
    pub kind: String,
    pub label: String,
    pub as_of: String,
    pub rows: Vec<CustomerRow>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct CustomerRow {
    pub id: String,
    pub account_ref: String,
    pub name: String,
    pub owner: String,
    pub status: String,
    pub debit: String,
    pub credit: String,
}

/// A balance in the debit or the credit column: (debit, credit).
fn columns(minor: i64, currency: &str) -> (String, String) {
    match minor {
        0 => (String::new(), String::new()),
        m if m < 0 => (format_amount(m.saturating_neg(), currency), String::new()),
        m => (String::new(), format_amount(m, currency)),
    }
}

fn kind_label(kind: &str) -> String {
    match kind {
        "cash_deposit" => "Cash deposit".into(),
        "card_charge" => "Card charge".into(),
        k => capitalize(&k.replace('_', " ")),
    }
}

fn refused(e: BrokerError) -> ApiError {
    match e {
        BrokerError::Rejected(msg) => PageError::BadRequest(capitalize(&msg)).into(),
        e => e.into(),
    }
}

fn bad(msg: &str) -> ApiError {
    PageError::BadRequest(msg.into()).into()
}

/// A date from the query string: "" or absent is none; anything else must be YYYY-MM-DD.
fn date(s: Option<&str>, what: &str) -> Result<Option<NaiveDate>, ApiError> {
    match s.filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .map(Some)
            .map_err(|_| bad(&format!("{what} is a date written YYYY-MM-DD."))),
    }
}

fn as_of_day(s: Option<&str>) -> Result<Option<NaiveDate>, ApiError> {
    let d = date(s, "As of")?;
    if d.is_some_and(|d| d >= dates::today()) {
        return Err(bad("Pick a day that's over: yesterday or before."));
    }
    Ok(d)
}

#[derive(Deserialize)]
struct AsOfParams {
    as_of: Option<String>,
}

async fn trial_balance(
    State(ctx): State<AppContext>,
    Query(p): Query<AsOfParams>,
) -> Result<Json<LedgerView>, ApiError> {
    let as_of = as_of_day(p.as_of.as_deref())?;
    let tb = ctx.broker.trial_balance(as_of).await.map_err(refused)?;
    Ok(Json(LedgerView::new(tb, dates::today())))
}

impl LedgerView {
    fn new(tb: gl::TrialBalance, today: NaiveDate) -> Self {
        let latest = today.pred_opt().unwrap_or(today);
        Self {
            as_of: tb.as_of.map(|d| d.to_string()).unwrap_or_default(),
            as_of_label: match tb.as_of {
                Some(d) => d.format("End of %B %-d, %Y").to_string(),
                None => "Now".into(),
            },
            latest_day: latest.to_string(),
            day_closed: tb.as_of.is_none() || tb.day_closed,
            blocks: tb
                .currencies
                .into_iter()
                .map(|b| {
                    let cur = b.currency.as_str();
                    let (mut debits, mut credits) = (0i64, 0i64);
                    let rows = b
                        .rows
                        .iter()
                        .map(|r| {
                            if r.balance_minor < 0 {
                                debits = debits.saturating_add(r.balance_minor.saturating_neg());
                            } else {
                                credits = credits.saturating_add(r.balance_minor);
                            }
                            let (debit, credit) = columns(r.balance_minor, cur);
                            TrialRowView {
                                account: r.account.clone(),
                                label: gl_label(&r.account),
                                is_customers: r.account == DEPOSITS || r.account == CARDS,
                                accounts: r.accounts.to_string(),
                                lines: r.lines.to_string(),
                                debit,
                                credit,
                            }
                        })
                        .collect();
                    BlockView {
                        currency: b.currency.clone(),
                        rows,
                        total_debit: format_amount(debits, cur),
                        total_credit: format_amount(credits, cur),
                        balanced: b.total_minor == 0,
                    }
                })
                .collect(),
        }
    }
}

#[derive(Deserialize)]
struct LinesParams {
    account: Option<String>,
    from: Option<String>,
    to: Option<String>,
    before: Option<String>,
}

async fn lines(
    State(ctx): State<AppContext>,
    Query(p): Query<LinesParams>,
) -> Result<Json<LinesView>, ApiError> {
    let account = p.account.unwrap_or_default();
    if !valid_gl_account(&account) {
        return Err(bad("That isn't a GL account (as GL:cash)."));
    }
    let from = date(p.from.as_deref(), "From")?;
    let to = date(p.to.as_deref(), "To")?;
    if let (Some(f), Some(t)) = (from, to)
        && f > t
    {
        return Err(bad("From must not be after to."));
    }
    let before = match p.before.as_deref().filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => Some(
            s.parse::<i64>()
                .ok()
                .filter(|b| *b > 0)
                .ok_or_else(|| bad("That isn't a page of lines."))?,
        ),
    };
    let g = ctx
        .broker
        .gl_lines(&account, from, to, before, PAGE)
        .await
        .map_err(refused)?;
    Ok(Json(LinesView::new(g)))
}

impl LinesView {
    fn new(g: gl::GlLines) -> Self {
        Self {
            label: gl_label(&g.account),
            from: g.from.map(|d| d.to_string()).unwrap_or_default(),
            to: g.to.map(|d| d.to_string()).unwrap_or_default(),
            balances: g
                .balances
                .iter()
                .map(|b| match columns(b.balance_minor, &b.currency) {
                    (d, c) if d.is_empty() && c.is_empty() => format!("0.00 {}", b.currency),
                    (d, c) if c.is_empty() => format!("{d} {} debit", b.currency),
                    (_, c) => format!("{c} {} credit", b.currency),
                })
                .collect(),
            rows: g
                .lines
                .into_iter()
                .map(|l| {
                    let (debit, credit) = columns(l.amount_minor, &l.currency);
                    LineRow {
                        line_id: l.line_id.to_string(),
                        entry_id: l.entry_id.to_string(),
                        at: l.at.format("%Y-%m-%d %H:%M:%S").to_string(),
                        kind: kind_label(&l.kind),
                        memo: l.memo,
                        instruction_id: l.instruction_id.map(|i| i.to_string()),
                        currency: l.currency,
                        debit,
                        credit,
                        others: l
                            .others
                            .into_iter()
                            .map(|a| OtherAccount {
                                label: if a.starts_with("GL:") {
                                    gl_label(&a)
                                } else {
                                    a.clone()
                                },
                                is_gl: a.starts_with("GL:"),
                                account: a,
                            })
                            .collect(),
                    }
                })
                .collect(),
            next_before: g.next_before.map(|b| b.to_string()),
            account: g.account,
        }
    }
}

#[derive(Deserialize)]
struct CustomersParams {
    kind: Option<String>,
    as_of: Option<String>,
}

async fn customers(
    State(ctx): State<AppContext>,
    Query(p): Query<CustomersParams>,
) -> Result<Json<CustomersView>, ApiError> {
    let kind = p.kind.unwrap_or_default();
    if kind != DEPOSITS && kind != CARDS {
        return Err(bad("Pick deposits or cards."));
    }
    let as_of = as_of_day(p.as_of.as_deref())?;
    let c = ctx
        .broker
        .customer_balances(&kind, as_of)
        .await
        .map_err(refused)?;
    Ok(Json(CustomersView {
        label: gl_label(&c.kind),
        kind: c.kind,
        as_of: c.as_of.map(|d| d.to_string()).unwrap_or_default(),
        rows: c
            .rows
            .into_iter()
            .map(|r| {
                let (debit, credit) = columns(r.balance_minor, &r.currency);
                CustomerRow {
                    id: r.id.to_string(),
                    account_ref: r.account_ref,
                    name: r.name,
                    owner: r.owner,
                    status: r.status.replace('_', " "),
                    debit,
                    credit,
                }
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::gl::{CurrencyBlock, TrialBalance, TrialRow};

    fn row(account: &str, balance_minor: i64) -> TrialRow {
        TrialRow {
            account: account.into(),
            accounts: 1,
            lines: 2,
            balance_minor,
        }
    }

    #[test]
    fn debits_and_credits() {
        assert_eq!(columns(-1250, "USD"), ("12.50".into(), String::new()));
        assert_eq!(columns(1250, "USD"), (String::new(), "12.50".into()));
        assert_eq!(columns(0, "USD"), (String::new(), String::new()));
        assert_eq!(columns(i64::MIN, "USD").1, "");
    }

    #[test]
    fn a_trial_balance() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 5).unwrap();
        let tb = TrialBalance {
            as_of: NaiveDate::from_ymd_opt(2026, 11, 30),
            day_closed: true,
            currencies: vec![CurrencyBlock {
                currency: "USD".into(),
                rows: vec![
                    row("GL:cash", -1_000_000),
                    row("GL:interest-expense", -41),
                    row(DEPOSITS, 1_000_041),
                ],
                total_minor: 0,
            }],
        };
        let v = LedgerView::new(tb, today);
        assert_eq!(v.as_of_label, "End of November 30, 2026");
        assert_eq!(v.latest_day, "2026-12-04");
        let b = &v.blocks[0];
        let rows: Vec<_> = b
            .rows
            .iter()
            .map(|r| {
                (
                    r.label.as_str(),
                    r.debit.as_str(),
                    r.credit.as_str(),
                    r.is_customers,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("Cash", "10,000.00", "", false),
                ("Interest expense", "0.41", "", false),
                ("Customer deposits", "", "10,000.41", true),
            ]
        );
        assert_eq!(
            (b.total_debit.as_str(), b.total_credit.as_str()),
            ("10,000.41", "10,000.41")
        );
        assert!(b.balanced);
    }

    #[test]
    fn dates_from_the_query() {
        assert_eq!(date(None, "x").unwrap(), None);
        assert_eq!(date(Some(""), "x").unwrap(), None);
        assert!(date(Some("2026-11-30"), "x").unwrap().is_some());
        for bad in ["2026-13-01", "30/11/2026", "2026-11-30'", "x"] {
            assert!(date(Some(bad), "x").is_err(), "{bad}");
        }
        assert!(as_of_day(Some(&dates::today().to_string())).is_err());
    }
}
