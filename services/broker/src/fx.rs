//! Quotes for payments abroad, and taking them when the payment is made.
//!
//! `POST /v1/fx/quotes` (the components, for the person signed in): the correspondent's
//! mid-market rate less `FX_MARGIN_BPS`, both amounts, held for two minutes. The person
//! gives what they send (USD) or what the payee should receive; the other is worked out
//! and rounded half-to-even. Creating the payment (`fx_quote_id`) takes the quote: it
//! must be unexpired, unused and issued to the same person, and the payment must be for
//! exactly its target amount, between the same two accounts. The rate is never worked
//! out again after that: Settlement pays what the instruction records.
//!
//! Each quote also fixes the Bank's flat fee ([`fx::abroad_fee_minor`]: wire $25, Bacs
//! and SEPA $5), in dollars on top of what's sent: the deposit must have both, holds
//! both, and pays both when the payment completes (the fee to `GL:fee-income`).
//!
//! Settings: `CORRESPONDENT_URL` / `CORRESPONDENT_TOKEN` (without a token, quotes are
//! refused and so are payments abroad), `FX_MARGIN_BPS` (default 100), `FX_CURRENCIES`
//! (what the Bank sends; default GBP, EUR and the wire currencies), `WIRE_LIMIT_USD`
//! (whole dollars a wire may cost, default 10,000,000).

use std::env;

use axum::{
    Extension, Json, Router,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
    middleware,
    routing::post,
};
use chrono::{DateTime, Utc};
use common::{
    accounts::WIRE_CURRENCIES,
    correspondent::CorrespondentClient,
    fx::{self, FxDetails, NewQuote, Quote},
    instructions::{Instruction, InstructionKind, MAX_AMOUNT_MINOR, NewInstruction, Rail},
    money,
};
use rust_decimal::Decimal;
use sqlx::PgConnection;

use crate::{
    AppState,
    account_checks::{self, Parties},
    auth::{self, Actor, Caller, Scope},
    error::AppError,
};

pub struct FxSettings {
    pub correspondent: Option<CorrespondentClient>,
    pub margin_bps: u32,
    /// What a wire may cost, in US cents.
    pub wire_limit_usd_minor: i64,
    /// Currencies the Bank sends.
    pub currencies: Vec<String>,
}

impl FxSettings {
    pub fn from_env() -> anyhow::Result<Self> {
        let correspondent = if common::correspondent::configured() {
            let client = CorrespondentClient::from_env()?;
            tracing::info!("correspondent bank at {}", client.base_url());
            Some(client)
        } else {
            tracing::warn!("no CORRESPONDENT_TOKEN: payments abroad are turned off");
            None
        };
        let margin_bps = match env::var("FX_MARGIN_BPS") {
            Ok(v) => v
                .trim()
                .parse()
                .ok()
                .filter(|m| *m <= fx::MAX_MARGIN_BPS)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "FX_MARGIN_BPS must be 0 to {} (basis points)",
                        fx::MAX_MARGIN_BPS
                    )
                })?,
            Err(_) => fx::DEFAULT_MARGIN_BPS,
        };
        let wire_limit_usd: i64 = match env::var("WIRE_LIMIT_USD") {
            Ok(v) => v
                .trim()
                .parse()
                .ok()
                .filter(|l| (1..=MAX_AMOUNT_MINOR / 100).contains(l))
                .ok_or_else(|| {
                    anyhow::anyhow!("WIRE_LIMIT_USD must be a whole number of dollars")
                })?,
            Err(_) => 10_000_000,
        };
        let currencies: Vec<String> = match env::var("FX_CURRENCIES") {
            Ok(v) => v
                .split(',')
                .map(|c| c.trim().to_ascii_uppercase())
                .filter(|c| !c.is_empty())
                .collect(),
            Err(_) => ["GBP", "EUR"]
                .into_iter()
                .chain(WIRE_CURRENCIES)
                .map(str::to_string)
                .collect(),
        };
        if let Some(bad) = currencies
            .iter()
            .find(|c| c.len() != 3 || !c.bytes().all(|b| b.is_ascii_uppercase()) || *c == "USD")
        {
            anyhow::bail!("FX_CURRENCIES: {bad} isn't a foreign currency code");
        }
        tracing::info!(margin_bps, wire_limit_usd, currencies = %currencies.join(","), "FX");
        Ok(Self {
            correspondent,
            margin_bps,
            wire_limit_usd_minor: wire_limit_usd * 100,
            currencies,
        })
    }

    pub(crate) fn check_wire_limit(&self, rail: Rail, source_minor: i64) -> Result<(), AppError> {
        if rail == Rail::Wire && source_minor > self.wire_limit_usd_minor {
            return Err(AppError::BadRequest(format!(
                "a wire can cost at most {} USD",
                money::format_amount(self.wire_limit_usd_minor, "USD")
            )));
        }
        Ok(())
    }
}

/// The rails that go through the correspondent, so take a quote.
pub fn is_foreign(rail: Rail) -> bool {
    matches!(rail, Rail::Bacs | Rail::Sepa | Rail::Wire)
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/fx/quotes", post(create_quote))
        .route_layer(middleware::from_fn_with_state(state, auth::any_caller))
}

async fn create_quote(
    State(s): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(actor): Extension<Actor>,
    payload: Result<Json<NewQuote>, JsonRejection>,
) -> Result<(StatusCode, Json<Quote>), AppError> {
    caller.require(Caller::App, "quote payments abroad")?;
    let person = actor.user()?.to_string();
    // A user is quoted only between their own accounts, like the payment itself.
    let scope = actor.scope()?;
    let q = payload
        .map(|Json(q)| q)
        .map_err(|e| AppError::BadRequest(e.body_text()))?;
    let debtor = q.debtor_account.trim();
    let creditor = q.creditor_account.trim();
    let (amount, sending) = match (q.send_amount_minor, q.receive_amount_minor) {
        (Some(a), None) => (a, true),
        (None, Some(a)) => (a, false),
        _ => {
            return Err(AppError::BadRequest(
                "give send_amount_minor or receive_amount_minor (one of them)".into(),
            ));
        }
    };
    if amount <= 0 || amount > MAX_AMOUNT_MINOR {
        return Err(AppError::BadRequest(format!(
            "the amount must be 1 to {MAX_AMOUNT_MINOR} (in minor units)"
        )));
    }
    let client = s.fx.correspondent.as_ref().ok_or_else(|| {
        AppError::Busy("payments abroad aren't available: there's no correspondent bank".into())
    })?;

    // Which currencies and rail: read the accounts, without holding them while the
    // correspondent answers.
    let (source_currency, target_currency) = {
        let mut tx = s.db.begin().await?;
        let accounts = account_checks::load(&mut tx, &[debtor, creditor]).await?;
        tx.rollback().await?;
        // To a user, someone else's account is as missing as one that doesn't exist.
        let currency = |r: &str| {
            accounts
                .get(r)
                .filter(|a| scope.owner().is_none_or(|o| a.owner == o))
                .map(|a| a.currency.clone())
        };
        let (Some(source), Some(target)) = (currency(debtor), currency(creditor)) else {
            return Err(AppError::BadRequest(match scope {
                Scope::All => "an account in the request doesn't exist".into(),
                Scope::Own(_) => "an account in the request isn't one of yours".into(),
            }));
        };
        let rail =
            account_checks::evaluate(&parties(debtor, creditor, &target, 1, &scope), &accounts)
                .map_err(AppError::BadRequest)?;
        if !is_foreign(rail) {
            return Err(AppError::BadRequest(format!(
                "{creditor} isn't an account abroad: there's nothing to quote"
            )));
        }
        (source, target)
    };
    if source_currency != "USD" {
        return Err(AppError::BadRequest(format!(
            "payments abroad are paid from US dollar accounts, and {debtor} is in {source_currency}"
        )));
    }
    if !s.fx.currencies.contains(&target_currency) {
        return Err(AppError::BadRequest(format!(
            "the Bank doesn't send {target_currency}"
        )));
    }

    let sheet = client
        .rates(&source_currency)
        .await
        .map_err(|e| AppError::Busy(e.to_string()))?;
    let mid = sheet
        .rates
        .get(&target_currency)
        .ok_or_else(|| AppError::Busy(format!("the correspondent has no {target_currency} rate")))
        .and_then(|r| {
            fx::parse_rate(r).map_err(|e| AppError::Busy(format!("the correspondent's rate: {e}")))
        })?;
    let rate = fx::customer_rate(mid, s.fx.margin_bps).map_err(AppError::Internal)?;
    let (source_minor, target_minor) = if sending {
        let target = fx::convert(amount, &source_currency, &target_currency, rate)
            .map_err(AppError::BadRequest)?;
        (amount, target)
    } else {
        let source = fx::source_for(amount, &source_currency, &target_currency, rate)
            .map_err(AppError::BadRequest)?;
        (source, amount)
    };
    if target_minor > MAX_AMOUNT_MINOR || source_minor > MAX_AMOUNT_MINOR {
        return Err(AppError::BadRequest("the amount is too large".into()));
    }

    // Now check properly, with the real amount (the rail's own limit), and keep it.
    let mut tx = s.db.begin().await?;
    let rail = account_checks::check(
        &mut tx,
        &parties(debtor, creditor, &target_currency, target_minor, &scope),
    )
    .await?
    .map_err(AppError::BadRequest)?;
    s.fx.check_wire_limit(rail, source_minor)?;
    let fee_minor = fx::rail_fee_minor(rail).unwrap_or(0);
    let id = fx::new_quote_id();
    let (quoted_at, expires_at): (DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO fx_quotes
             (id, issued_to, debtor_account, creditor_account, source_amount_minor,
              source_currency, target_amount_minor, target_currency, rate, mid_rate,
              margin_bps, rate_source, expires_at, fee_minor)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                 now() + make_interval(secs => $13), $14)
         RETURNING quoted_at, expires_at",
    )
    .bind(&id)
    .bind(&person)
    .bind(debtor)
    .bind(creditor)
    .bind(source_minor)
    .bind(&source_currency)
    .bind(target_minor)
    .bind(&target_currency)
    .bind(rate)
    .bind(mid)
    .bind(s.fx.margin_bps as i32)
    .bind(&sheet.source)
    .bind(fx::QUOTE_SECONDS as f64)
    .bind(fee_minor)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!(%rail, %target_currency, %rate, fee_minor, "quote issued");
    Ok((
        StatusCode::CREATED,
        Json(Quote {
            id,
            rail,
            debtor_account: debtor.to_string(),
            creditor_account: creditor.to_string(),
            source_amount_minor: source_minor,
            source_currency,
            fee_minor,
            target_amount_minor: target_minor,
            target_currency,
            rate: rate.normalize().to_string(),
            mid_rate: mid.normalize().to_string(),
            margin_bps: s.fx.margin_bps,
            rate_source: sheet.source,
            quoted_at,
            expires_at,
        }),
    ))
}

fn parties<'a>(
    debtor: &'a str,
    creditor: &'a str,
    currency: &'a str,
    amount: i64,
    scope: &'a Scope,
) -> Parties<'a> {
    Parties {
        kind: InstructionKind::Payment,
        currency,
        amount_minor: amount,
        debtor,
        creditor,
        only_owner: scope.owner(),
    }
}

#[derive(sqlx::FromRow)]
struct QuoteRow {
    issued_to: String,
    debtor_account: String,
    creditor_account: String,
    source_amount_minor: i64,
    source_currency: String,
    fee_minor: i64,
    target_amount_minor: i64,
    target_currency: String,
    rate: Decimal,
    mid_rate: Decimal,
    margin_bps: i32,
    rate_source: String,
    quoted_at: DateTime<Utc>,
    used: bool,
    expired: bool,
}

/// Take quote `id` for `new`, made by `person` on `rail`, inside the transaction that
/// creates the instruction: lock it, check it, and mark it used.
pub async fn take(
    conn: &mut PgConnection,
    settings: &FxSettings,
    id: &str,
    person: &str,
    new: &NewInstruction,
    rail: Rail,
) -> Result<FxDetails, AppError> {
    let q = sqlx::query_as::<_, QuoteRow>(
        "SELECT issued_to, debtor_account, creditor_account, source_amount_minor,
                source_currency, fee_minor, target_amount_minor, target_currency, rate, mid_rate,
                margin_bps, rate_source, quoted_at, used_at IS NOT NULL AS used,
                expires_at <= now() AS expired
         FROM fx_quotes WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| AppError::BadRequest(format!("there's no quote {id}")))?;
    if q.issued_to != person {
        return Err(AppError::Forbidden(
            "that quote was given to someone else: get your own".into(),
        ));
    }
    if q.used {
        return Err(AppError::Conflict(
            "that quote has been used already: get a new one".into(),
        ));
    }
    if q.expired {
        return Err(AppError::Conflict(
            "that quote has expired: get a new one".into(),
        ));
    }
    if q.debtor_account != new.debtor_account || q.creditor_account != new.creditor_account {
        return Err(AppError::BadRequest(
            "the payment isn't between the accounts its quote is for".into(),
        ));
    }
    if q.target_amount_minor != new.amount_minor || q.target_currency != new.currency {
        return Err(AppError::BadRequest(format!(
            "the payment must be for its quote's {} {}",
            money::format_amount(q.target_amount_minor, &q.target_currency),
            q.target_currency
        )));
    }
    settings.check_wire_limit(rail, q.source_amount_minor)?;
    sqlx::query("UPDATE fx_quotes SET used_at = now() WHERE id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(FxDetails {
        source_amount_minor: q.source_amount_minor,
        source_currency: q.source_currency,
        fee_minor: q.fee_minor,
        rate: q.rate.normalize().to_string(),
        mid_rate: q.mid_rate.normalize().to_string(),
        margin_bps: u32::try_from(q.margin_bps)
            .map_err(|_| AppError::Internal(format!("quote {id} has margin {}", q.margin_bps)))?,
        quote_id: id.to_string(),
        rate_source: q.rate_source,
        quoted_at: q.quoted_at,
    })
}

/// The exchange rate for `i`, a payment abroad being sent: the correspondent's rate now,
/// less the Bank's margin, for what the payee receives. Kept as a quote of its own (used
/// at once, issued to whoever made the payment) so its id and source are on record. The
/// fee stays what the payment was made with.
pub async fn fix_rate(s: &AppState, i: &Instruction) -> Result<FxDetails, AppError> {
    let client = s.fx.correspondent.as_ref().ok_or_else(|| {
        AppError::Busy("payments abroad aren't available: there's no correspondent bank".into())
    })?;
    let estimate = i
        .fx
        .as_ref()
        .ok_or_else(|| AppError::Internal(format!("instruction {}: abroad with no fx", i.id)))?;
    let source_currency = estimate.source_currency.clone();
    let sheet = client
        .rates(&source_currency)
        .await
        .map_err(|e| AppError::Busy(e.to_string()))?;
    let mid = sheet
        .rates
        .get(&i.currency)
        .ok_or_else(|| AppError::Busy(format!("the correspondent has no {} rate", i.currency)))
        .and_then(|r| {
            fx::parse_rate(r).map_err(|e| AppError::Busy(format!("the correspondent's rate: {e}")))
        })?;
    let rate = fx::customer_rate(mid, s.fx.margin_bps).map_err(AppError::Internal)?;
    let source_minor = fx::source_for(i.amount_minor, &source_currency, &i.currency, rate)
        .map_err(AppError::BadRequest)?;
    s.fx.check_wire_limit(i.rail, source_minor)?;
    let id = fx::new_quote_id();
    let quoted_at: DateTime<Utc> = sqlx::query_scalar(
        "INSERT INTO fx_quotes
             (id, issued_to, debtor_account, creditor_account, source_amount_minor,
              source_currency, target_amount_minor, target_currency, rate, mid_rate,
              margin_bps, rate_source, expires_at, fee_minor, used_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, now() + interval '1 second', $13,
                 now())
         RETURNING quoted_at",
    )
    .bind(&id)
    .bind(&i.submitted_by)
    .bind(&i.debtor_account)
    .bind(&i.creditor_account)
    .bind(source_minor)
    .bind(&source_currency)
    .bind(i.amount_minor)
    .bind(&i.currency)
    .bind(rate)
    .bind(mid)
    .bind(s.fx.margin_bps as i32)
    .bind(&sheet.source)
    .bind(estimate.fee_minor)
    .fetch_one(&s.db)
    .await?;
    Ok(FxDetails {
        source_amount_minor: source_minor,
        source_currency,
        fee_minor: estimate.fee_minor,
        rate: rate.normalize().to_string(),
        mid_rate: mid.normalize().to_string(),
        margin_bps: s.fx.margin_bps,
        quote_id: id,
        rate_source: sheet.source,
        quoted_at,
    })
}
