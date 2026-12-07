//! Account Management, for the Bank's own accounts (ACC-): the rules behind its API
//! ([`crate::api`] and the statement here; the React frontend draws the pages at
//! `/accounts` and `/accounts/accounts/{id}`), and `GET /summary.json`, its card's
//! numbers on the Bank's home page.
//!
//! Each account shows its balance from the Broker's ledger: a deposit what's in it (and
//! what it may spend, less payments out still on their way), a card what's owed on it.
//!
//! Everyone sees only their own accounts; only an admin opens them (for whoever they
//! name), sees them all with their owners, and may freeze, close or give one away. The Broker enforces all of that; the API only offers what's allowed.
//!
//! The Bank issues each account's number (and a credit card's card number and expiry)
//! itself, so opening one only asks for the holder and the kind. Accounts at other banks
//! are under External accounts, at `/accounts/external`; bills in Bill Payment. Numbers are only ever shown
//! masked: this app never sees a full one.

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use common::{
    accounts::{
        Account, AccountFamily, AccountKind, AccountStatus, NewBankAccount, NewBankAccountDetails,
        OpeningDeposit,
    },
    bank_identity::CURRENCY,
    deposit_days::AccruedInterest,
    ledger::StatementLine,
    money::{format_amount, parse_amount},
    owner_groups::{self, OwnerHead},
    webapi::ApiError,
    webapp::{AppContext, HomeLine, HomeSummary, PageError},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// How many accounts the list shows (newest first).
pub(crate) const LIST_LIMIT: i64 = 50;

/// The kinds the Bank opens.
const KINDS: [AccountKind; 2] = [AccountKind::Deposit, AccountKind::CreditCard];

pub fn routes() -> Router<AppContext> {
    Router::new().route("/summary.json", get(summary_json))
}

/// Headline numbers for this function's card on the Bank's home page.
async fn summary_json(State(ctx): State<AppContext>) -> Result<axum::Json<HomeSummary>, PageError> {
    let s = ctx.broker.summary().await?;
    let line = |label: &str, status| HomeLine {
        label: label.into(),
        value: s
            .account_count(Some(AccountFamily::Bank), status)
            .to_string(),
    };
    Ok(axum::Json(HomeSummary {
        lines: vec![
            line("Pending funding", AccountStatus::PendingFunding),
            line("Active", AccountStatus::Active),
            line("Dormant", AccountStatus::Dormant),
            line("Frozen", AccountStatus::Frozen),
        ],
    }))
}

// ---- The list ----

/// One account, formatted for display, with the actions its status allows.
pub(crate) struct Row {
    pub(crate) id: i64,
    pub(crate) account_ref: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    /// Deposit: the routing number; credit card: its expiry.
    pub(crate) detail_label: &'static str,
    pub(crate) detail: String,
    /// Always masked, e.g. "XXXXXX0007".
    pub(crate) number: String,
    /// A credit card's limit, e.g. "5,000.00"; "" for deposits.
    pub(crate) limit: String,
    /// "Balance" (a deposit) or "Owed" (a card).
    pub(crate) balance_label: &'static str,
    /// What's in it, or owed on it, e.g. "10,000.00".
    pub(crate) balance: String,
    /// A deposit with payments out on their way: what it may spend; else "".
    pub(crate) available: String,
    pub(crate) is_card: bool,
    pub(crate) currency: String,
    pub(crate) status: AccountStatus,
    pub(crate) opened: String,
    /// Who it belongs to (shown to admins).
    pub(crate) owner: String,
    pub(crate) can_freeze: bool,
    pub(crate) can_unfreeze: bool,
    pub(crate) can_close: bool,
    /// A deposit's product and version, "Basic Checking v1"; else "".
    pub(crate) product: String,
    /// That version's terms in one line; else "".
    pub(crate) terms: String,
    /// That version's id; else "".
    pub(crate) version_id: String,
    /// A certificate of deposit's term.
    pub(crate) certificate: Option<common::certificates::Certificate>,
    /// Admins: the owner's heading, on their first row.
    pub(crate) head: Option<OwnerHead>,
}

impl From<Account> for Row {
    fn from(a: Account) -> Self {
        let s = a.status;
        let d = &a.details;
        let (detail_label, detail) = match (a.kind, d.card_exp_month, d.card_exp_year) {
            (AccountKind::CreditCard, Some(m), Some(y)) => ("Expires", format!("{m:02}/{y}")),
            _ => ("Routing", d.routing_number.clone().unwrap_or_default()),
        };
        Self {
            id: a.id,
            kind: a.kind_label(),
            detail_label,
            detail,
            number: a.number_display(),
            limit: d
                .credit_limit_minor
                .map(|l| format_amount(l, &a.currency))
                .unwrap_or_default(),
            balance_label: if a.kind == AccountKind::CreditCard {
                "Owed"
            } else {
                "Balance"
            },
            balance: a
                .owed_minor()
                .or(a.balance_minor)
                .map(|m| format_amount(m, &a.currency))
                .unwrap_or_default(),
            available: match (a.kind, a.held_minor, a.available_minor()) {
                (AccountKind::Deposit, Some(h), Some(av)) if h != 0 => {
                    format_amount(av, &a.currency)
                }
                _ => String::new(),
            },
            is_card: a.kind == AccountKind::CreditCard,
            opened: a.created_at.format("%Y-%m-%d").to_string(),
            owner: a.owner,
            account_ref: a.account_ref,
            name: a.name,
            currency: a.currency,
            status: s,
            can_freeze: s.can_become(AccountStatus::Frozen),
            can_unfreeze: s == AccountStatus::Frozen && s.can_become(AccountStatus::Active),
            can_close: s.can_become(AccountStatus::Closed),
            product: a
                .product
                .as_ref()
                .map(|p| format!("{} v{}", p.name, p.version))
                .unwrap_or_default(),
            terms: a
                .product
                .as_ref()
                .map(|p| p.terms.summary())
                .unwrap_or_default(),
            version_id: a
                .product
                .as_ref()
                .map(|p| p.version_id.to_string())
                .unwrap_or_default(),
            certificate: a.certificate,
            head: None,
        }
    }
}

pub(crate) fn parse_filter(raw: Option<&str>) -> Result<Option<AccountStatus>, PageError> {
    match raw {
        None | Some("") => Ok(None),
        Some(s) => s.parse().map(Some).map_err(PageError::BadRequest),
    }
}

pub(crate) fn parse_kind(raw: &str) -> Result<AccountKind, PageError> {
    let kind: AccountKind = raw.parse().map_err(PageError::BadRequest)?;
    if KINDS.contains(&kind) {
        Ok(kind)
    } else {
        Err(PageError::BadRequest(format!(
            "the Bank doesn't open {} accounts here: accounts at other banks are under Money",
            kind.label()
        )))
    }
}

/// An admin's list, each owner's accounts together under a heading; a user's as it is.
pub(crate) fn grouped(accounts: Vec<Account>, admin: bool) -> Vec<(Option<OwnerHead>, Account)> {
    if admin {
        owner_groups::group(accounts, "account")
    } else {
        accounts.into_iter().map(|a| (None, a)).collect()
    }
}

// ---- Opening one ----

/// The open-account form as posted (and as shown again after a refusal: nothing in it
/// is sensitive, the Bank issues the numbers).
#[derive(Deserialize)]
pub struct OpenForm {
    #[serde(default)]
    pub(crate) kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    account_type: String,
    #[serde(default)]
    credit_limit: String,
    /// Admins only: whose account it is (blank: the admin's own).
    #[serde(default)]
    owner: String,
    /// A deposit's product (its id); blank: the oldest active product of `account_type`.
    #[serde(default)]
    product_id: String,
    /// Where the opening deposit comes from: "cash" (or blank), or ACC-/EXT- of the owner's.
    #[serde(default)]
    opening_source: String,
    /// The opening deposit; blank for none.
    #[serde(default)]
    opening_amount: String,
}

impl OpenForm {
    pub(crate) fn to_new_account(&self, kind: AccountKind) -> Result<NewBankAccount, String> {
        let details = match kind {
            AccountKind::CreditCard => NewBankAccountDetails::CreditCard {
                credit_limit_minor: parse_amount(&self.credit_limit, CURRENCY)
                    .map_err(|e| format!("credit limit: {e}"))?,
            },
            // A product, or only the type: the Broker then opens it on that type's oldest
            // active product.
            _ => {
                let product_id = match self.product_id.trim() {
                    "" => None,
                    id => Some(
                        id.parse::<i64>()
                            .map_err(|_| "choose a product from the list".to_string())?,
                    ),
                };
                let account_type = match (product_id, self.account_type.trim()) {
                    (Some(_), "") => None,
                    (_, t) => Some(t.parse()?),
                };
                let opening_deposit = match self.opening_amount.trim() {
                    "" => None,
                    amount => {
                        let source = self.opening_source.trim();
                        let source = if source.is_empty() || source.eq_ignore_ascii_case("cash") {
                            OpeningDeposit::CASH.to_string()
                        } else {
                            source.to_ascii_uppercase()
                        };
                        let d = OpeningDeposit {
                            source,
                            amount_minor: parse_amount(amount, CURRENCY)
                                .map_err(|e| format!("opening deposit: {e}"))?,
                        };
                        d.validate()?;
                        Some(d)
                    }
                };
                NewBankAccountDetails::Deposit {
                    account_type,
                    product_id,
                    opening_deposit,
                }
            }
        };
        let owner = self.owner.trim();
        Ok(NewBankAccount {
            name: self.name.clone(),
            details,
            owner: (!owner.is_empty()).then(|| owner.to_string()),
        })
    }
}

// ---- Status changes ----

/// Why a status change was refused, in words (the API says the same).
pub(crate) fn refusal(account: &Account, next: AccountStatus) -> String {
    if account.status == next {
        format!(
            "Account {} is already {}.",
            account.account_ref, account.status
        )
    } else {
        format!(
            "Account {} is {} and can't be {}.",
            account.account_ref,
            account.status,
            match next {
                AccountStatus::Active => "unfrozen",
                AccountStatus::Frozen => "frozen",
                AccountStatus::Closed => "closed",
                AccountStatus::PendingFunding => "made pending",
                AccountStatus::Dormant => "made dormant",
            }
        )
    }
}

// ---- A statement ----

/// How many lines a statement shows.
const STATEMENT_LIMIT: i64 = 100;

/// One statement line, formatted.
struct Line {
    at: String,
    what: String,
    /// The instruction behind it, for a link.
    instruction_id: Option<i64>,
    amount: String,
    is_credit: bool,
    balance: String,
}

impl Line {
    fn new(l: StatementLine, card: bool) -> Self {
        // A card's balance reads as what's owed: shown positive.
        let balance = if card {
            format_amount((-l.balance_after_minor).max(0), &l.currency)
        } else {
            format_amount(l.balance_after_minor, &l.currency)
        };
        Self {
            at: l.at.format("%Y-%m-%d %H:%M").to_string(),
            what: l.describe(),
            instruction_id: l.instruction_id,
            is_credit: l.amount_minor > 0,
            amount: format_amount(l.amount_minor, &l.currency),
            balance,
        }
    }
}

/// One account and its latest lines, as the statement shows them (page and API).
async fn load_statement(ctx: &AppContext, id: i64) -> Result<(Row, Vec<Line>, String), PageError> {
    let account = ctx.broker.get_account(AccountFamily::Bank, id).await?;
    let lines = ctx.broker.ledger(id, STATEMENT_LIMIT).await?;
    let card = account.kind == AccountKind::CreditCard;
    let interest = if card {
        String::new()
    } else {
        // Only a nicety on the page: a statement without it beats no statement.
        match ctx.broker.accrued_interest(id).await {
            Ok(a) => interest_line(&a, &account.currency),
            Err(e) => {
                tracing::warn!(account = id, error = %e, "interest earned not shown");
                String::new()
            }
        }
    };
    Ok((
        Row::from(account),
        lines.into_iter().map(|l| Line::new(l, card)).collect(),
        interest,
    ))
}

/// "1.23 earned 2026-12-01 through 2026-12-04, paid at the end of the month"; "" when
/// no day has closed since it was last paid (or since it opened).
fn interest_line(a: &AccruedInterest, currency: &str) -> String {
    match (a.since, a.through) {
        (Some(since), Some(through)) if since == through => format!(
            "{} earned on {since}, paid at the end of the month",
            format_amount(a.accrued_minor, currency)
        ),
        (Some(since), Some(through)) => format!(
            "{} earned {since} through {through}, paid at the end of the month",
            format_amount(a.accrued_minor, currency)
        ),
        _ => String::new(),
    }
}

/// Under `/accounts/api`.
pub fn api_routes() -> Router<AppContext> {
    Router::new().route("/accounts/{id}", get(statement_json))
}

/// `GET /accounts/api/accounts/{id}`: an account's statement, for the frontend.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Statement {
    pub account: StatementAccount,
    /// Newest first, at most `limit`.
    pub lines: Vec<StatementEntry>,
    pub limit: i32,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct StatementAccount {
    pub account_ref: String,
    pub name: String,
    /// "Checking deposit", "Credit card".
    pub kind: String,
    /// Always masked: "XXXXXX0007".
    pub number: String,
    /// "pending_funding", "active", "frozen" or "closed".
    pub status: String,
    /// "Balance" (a deposit) or "Owed" (a card).
    pub balance_label: String,
    /// "10,000.00".
    pub balance: String,
    pub currency: String,
    /// A deposit with payments out on their way: what it may spend; else "".
    pub available: String,
    /// A card's limit; "" for deposits.
    pub limit: String,
    /// A deposit's product and version, "Basic Checking v1"; else "".
    pub product: String,
    /// That version's terms in one line; else "".
    pub terms: String,
    /// A deposit's interest earned and not yet paid, in words; else "".
    pub interest: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct StatementEntry {
    /// "2026-11-29 14:03".
    pub at: String,
    pub what: String,
    /// The instruction behind it.
    pub instruction_id: Option<String>,
    /// "12.50" (a credit) or "-12.50".
    pub amount: String,
    pub is_credit: bool,
    pub balance: String,
}

async fn statement_json(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> Result<Json<Statement>, ApiError> {
    let (a, lines, interest) = load_statement(&ctx, id).await?;
    Ok(Json(Statement {
        account: StatementAccount {
            account_ref: a.account_ref,
            name: a.name,
            kind: a.kind,
            number: a.number,
            status: a.status.as_str().into(),
            balance_label: a.balance_label.into(),
            balance: a.balance,
            currency: a.currency,
            available: a.available,
            limit: a.limit,
            product: a.product,
            terms: a.terms,
            interest,
        },
        lines: lines
            .into_iter()
            .map(|l| StatementEntry {
                at: l.at,
                what: l.what,
                instruction_id: l.instruction_id.map(|i| i.to_string()),
                amount: l.amount,
                is_credit: l.is_credit,
                balance: l.balance,
            })
            .collect(),
        limit: STATEMENT_LIMIT as i32,
    }))
}
