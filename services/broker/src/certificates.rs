//! Certificates of deposit (`common::certificates`): each CD's term, what happens when it
//! matures, and closing one early.
//!
//! | Method | Path                                       | What                                   |
//! |--------|--------------------------------------------|----------------------------------------|
//! | GET    | `/v1/bank-accounts/{id}/certificate`       | What closing it now would pay ([`CloseQuote`]) |
//! | PUT    | `/v1/bank-accounts/{id}/certificate`       | What happens at maturity ([`MaturityChoice`]) |
//! | POST   | `/v1/bank-accounts/{id}/certificate/close` | Close it now, paying into one of the owner's deposits |
//!
//! Its owner or an admin; anyone else's is a 404. The money goes only ever to a deposit
//! of the CD's own owner (not another CD), whoever asks.
//!
//! The rest happens by itself:
//! - [`open`]: a new CD's row, when it's opened (`accounts.rs`).
//! - [`start_if_funded`]: its term begins when its opening deposit is posted
//!   (`ledger::post_lines_at`).
//! - [`day_closed`]: as the Broker closes each day (`deposit_days.rs`), after the
//!   interest: CDs maturing in [`NOTICE_DAYS`] are told so, and those maturing tomorrow
//!   renew or pay out, dated at the end of the day. A frozen CD waits until it's unfrozen.
//!
//! The rules that keep money out of and in a CD otherwise (never a payment's source; no
//! money in once funded) are in `account_checks.rs` and `ledger::cash_deposit`.

use axum::{
    Extension, Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    middleware,
    routing::{get, post},
};
use chrono::{DateTime, Days, NaiveDate, Utc};
use common::{
    accounts::{Account, AccountFamily, AccountKind, AccountStatus},
    certificates::{
        AtMaturity, CloseQuote, EarlyClose, GRACE_DAYS, MaturityChoice, NOTICE_DAYS, maturity,
        penalty,
    },
    dates,
    money::format_amount,
    notices::NoticeKind,
    products::term_label,
};
use sqlx::PgConnection;

use crate::{
    AppState, accounts, audit,
    auth::{self, Actor, Scope},
    error::AppError,
    ledger, notices,
};

const USD: &str = "USD";

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/bank-accounts/{id}/certificate", get(quote).put(choose))
        .route(
            "/v1/bank-accounts/{id}/certificate/close",
            post(close_early),
        )
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

fn usd(minor: i64) -> String {
    format!("{} USD", format_amount(minor, USD))
}

/// A new CD's row: no term until it's funded; renews at maturity unless its owner says.
pub async fn open(conn: &mut PgConnection, account_ref: &str) -> Result<(), AppError> {
    sqlx::query("INSERT INTO certificates (account_ref) VALUES ($1)")
        .bind(account_ref)
        .execute(conn)
        .await?;
    Ok(())
}

/// Money was posted into `account_ref`: if it's a CD now active whose term hasn't begun,
/// that was its opening deposit, so the term begins today.
pub async fn start_if_funded(conn: &mut PgConnection, account_ref: &str) -> Result<(), AppError> {
    let waiting: Option<(i32, i64)> = sqlx::query_as(
        "SELECT v.term_months, ledger_posted(a.account_ref)
         FROM certificates c
         JOIN bank_accounts a ON a.account_ref = c.account_ref
         JOIN deposit_product_versions v ON v.id = a.product_version_id
         WHERE c.account_ref = $1 AND c.started_on IS NULL AND a.status = 'active'
           AND v.term_months IS NOT NULL
           AND ledger_posted(a.account_ref) >= GREATEST(v.min_opening_minor, 1)
         FOR UPDATE OF c",
    )
    .bind(account_ref)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((term, principal)) = waiting else {
        return Ok(());
    };
    let today = dates::today();
    let matures = maturity(today, term)
        .ok_or_else(|| AppError::Internal(format!("{account_ref}: a term out of range")))?;
    sqlx::query(
        "UPDATE certificates SET started_on = $2, matures_on = $3, principal_minor = $4,
                updated_at = now()
         WHERE account_ref = $1",
    )
    .bind(account_ref)
    .bind(today)
    .bind(matures)
    .bind(principal)
    .execute(&mut *conn)
    .await?;
    audit::record(
        conn,
        &broker(),
        "certificate.started",
        &format!("account {account_ref}"),
        &format!(
            "funded with {}: a {} term from {today}, maturing {matures}",
            usd(principal),
            term_label(term)
        ),
    )
    .await?;
    tracing::info!(account_ref, %matures, "certificate term began");
    Ok(())
}

/// The Broker acting by itself.
fn broker() -> Actor {
    Actor::service(
        auth::Caller::Settlement,
        common::deposit_days::CLOSED_BY_BROKER,
    )
}

/// Why `account_ref` won't take money in now, if it won't: it's a CD that's been funded.
/// (Only its opening deposit goes in; interest is the Bank's own posting.)
pub async fn refuse_money_in(conn: &mut PgConnection, account_ref: &str) -> Result<(), AppError> {
    let funded: Option<bool> = sqlx::query_scalar(
        "SELECT started_on IS NOT NULL FROM certificates WHERE account_ref = $1",
    )
    .bind(account_ref)
    .fetch_optional(conn)
    .await?;
    if funded == Some(true) {
        return Err(AppError::Conflict(format!(
            "{account_ref} is a certificate of deposit: it takes money in only once, when it opens"
        )));
    }
    Ok(())
}

// ---- What a CD holds, and what closing it would pay ----

#[derive(sqlx::FromRow)]
struct Term {
    started_on: Option<NaiveDate>,
    matures_on: Option<NaiveDate>,
    principal_minor: Option<i64>,
    grace_ends: Option<NaiveDate>,
    apy_bps: i32,
    penalty_days: Option<i32>,
}

async fn term(conn: &mut PgConnection, account_ref: &str) -> Result<Term, AppError> {
    sqlx::query_as(
        "SELECT c.started_on, c.matures_on, c.principal_minor, c.grace_ends, v.apy_bps,
                v.penalty_days
         FROM certificates c
         JOIN bank_accounts a ON a.account_ref = c.account_ref
         JOIN deposit_product_versions v ON v.id = a.product_version_id
         WHERE c.account_ref = $1",
    )
    .bind(account_ref)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::Internal(format!("{account_ref} has no certificate row")))
}

/// Interest `account_ref` earned since the last month end, to the cent: what the month
/// end would pay. Paid as it closes instead, or, when it renews, counted in what the new
/// term begins with.
async fn accrued_since_month_end(
    conn: &mut PgConnection,
    account_ref: &str,
) -> Result<i64, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(round(sum(accrued)), 0)::bigint FROM deposit_accruals
         WHERE account_ref = $1
           AND day > COALESCE((SELECT max(day) FROM deposit_month_ends), '-infinity'::date)",
    )
    .bind(account_ref)
    .fetch_one(conn)
    .await?)
}

/// What closing `account_ref` on `today` pays.
async fn close_quote(
    conn: &mut PgConnection,
    account_ref: &str,
    today: NaiveDate,
) -> Result<CloseQuote, AppError> {
    let t = term(conn, account_ref).await?;
    let balance = ledger::posted(conn, account_ref).await?;
    let accrued = accrued_since_month_end(conn, account_ref).await?;
    let total = balance
        .checked_add(accrued)
        .ok_or_else(|| AppError::Internal("balance out of range".into()))?;
    let earned = t
        .principal_minor
        .map_or(0, |p| total.saturating_sub(p).max(0));
    let days = t.penalty_days.unwrap_or(0);
    let penalty_free = match (t.started_on, t.matures_on, t.grace_ends) {
        (None, _, _) => Some("its term hasn't begun: it isn't funded yet".to_string()),
        (_, Some(m), _) if m <= today => Some(format!("it matured on {m}")),
        (_, _, Some(g)) if today < g => Some(format!(
            "it renewed, and may be closed without a penalty until {}",
            g.pred_opt().unwrap_or(g)
        )),
        _ if days == 0 => Some("its product has no early-close penalty".into()),
        _ => None,
    };
    let penalty_minor = if penalty_free.is_some() {
        0
    } else {
        penalty(balance, t.apy_bps, days, earned)
    };
    Ok(CloseQuote {
        balance_minor: balance,
        accrued_minor: accrued,
        earned_minor: earned,
        penalty_minor,
        payout_minor: total.saturating_sub(penalty_minor),
        penalty_free,
    })
}

/// A CD of the person's (or, for an admin, anyone's): 404 if it isn't theirs, 400 if it
/// isn't a CD.
async fn their_certificate(
    conn: &mut PgConnection,
    id: i64,
    scope: &Scope,
) -> Result<Account, AppError> {
    let account = accounts::load(conn, AccountFamily::Bank, id, scope).await?;
    if account.kind != AccountKind::Deposit || !account.is_certificate() {
        return Err(AppError::BadRequest(format!(
            "{} isn't a certificate of deposit",
            account.account_ref
        )));
    }
    Ok(account)
}

/// `pay_to`, if it can take a CD's money: a deposit of `owner`'s, open (active or
/// dormant), in USD, and not a CD. Anything else reads as not theirs, so nothing is
/// learned about other people's accounts.
async fn payee_deposit(
    conn: &mut PgConnection,
    pay_to: &str,
    owner: &str,
    from: &str,
) -> Result<String, AppError> {
    let pay_to = pay_to.trim();
    let ok: Option<String> = sqlx::query_scalar(
        "SELECT a.account_ref FROM bank_accounts a
         JOIN deposit_product_versions v ON v.id = a.product_version_id
         JOIN deposit_products p ON p.id = v.product_id
         WHERE a.account_ref = $1 AND a.owner = $2 AND a.kind = 'deposit'
           AND a.status IN ('active', 'dormant') AND a.currency = 'USD'
           AND p.kind <> 'certificate' AND a.account_ref <> $3
         FOR SHARE OF a",
    )
    .bind(pay_to)
    .bind(owner)
    .bind(from)
    .fetch_optional(conn)
    .await?;
    ok.ok_or_else(|| {
        AppError::BadRequest(format!(
            "{pay_to:?} isn't an open checking or savings account of the certificate's owner"
        ))
    })
}

fn body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, AppError> {
    payload
        .map(|Json(v)| v)
        .map_err(|e| AppError::BadRequest(e.body_text()))
}

/// `GET /v1/bank-accounts/{id}/certificate`.
async fn quote(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<CloseQuote>, AppError> {
    let scope = actor.scope()?;
    let mut conn = s.db.acquire().await?;
    let account = their_certificate(&mut conn, id, &scope).await?;
    Ok(Json(
        close_quote(&mut conn, &account.account_ref, dates::today()).await?,
    ))
}

/// `PUT /v1/bank-accounts/{id}/certificate`: renew at maturity, or pay out.
async fn choose(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<MaturityChoice>, JsonRejection>,
) -> Result<Json<Account>, AppError> {
    let scope = actor.scope()?;
    let choice = body(payload)?;
    let mut tx = s.db.begin().await?;
    let account = their_certificate(&mut tx, id, &scope).await?;
    let r = account.account_ref.as_str();
    if account.status == AccountStatus::Closed {
        return Err(AppError::Conflict(format!("{r} is closed")));
    }
    let pay_out_to = match (choice.at_maturity, choice.pay_out_to.as_deref()) {
        (AtMaturity::Renew, None) => None,
        (AtMaturity::Renew, Some(_)) => {
            return Err(AppError::BadRequest(
                "a certificate that renews isn't paid anywhere: leave out pay_out_to".into(),
            ));
        }
        (AtMaturity::PayOut, None) => {
            return Err(AppError::BadRequest(
                "say which of your deposits it's paid into (pay_out_to)".into(),
            ));
        }
        (AtMaturity::PayOut, Some(to)) => {
            Some(payee_deposit(&mut tx, to, &account.owner, r).await?)
        }
    };
    sqlx::query(
        "UPDATE certificates SET at_maturity = $2, pay_out_to = $3, updated_at = now()
         WHERE account_ref = $1",
    )
    .bind(r)
    .bind(choice.at_maturity.as_str())
    .bind(&pay_out_to)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut tx,
        &actor,
        "certificate.choice",
        &format!("account {r}"),
        &match &pay_out_to {
            Some(to) => format!("at maturity: pay out to {to}"),
            None => "at maturity: renew".into(),
        },
    )
    .await?;
    let account = accounts::load(&mut tx, AccountFamily::Bank, id, &Scope::All).await?;
    tx.commit().await?;
    tracing::info!(id, at_maturity = %choice.at_maturity, "certificate maturity choice");
    Ok(Json(account))
}

/// Instructions on their way into `account_ref` (one made while it waited for its
/// opening deposit): it can't close while one is.
async fn in_flight(conn: &mut PgConnection, account_ref: &str) -> Result<i64, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM payment_instructions
         WHERE (debtor_account = $1 OR creditor_account = $1)
           AND status IN ('pending', 'submitted')",
    )
    .bind(account_ref)
    .fetch_one(conn)
    .await?)
}

/// Empty CD `from` into `to` and close it: its interest since the month end, less
/// `penalty_minor`, all of it dated `at` (now, if None).
#[allow(clippy::too_many_arguments)]
async fn pay_out_and_close(
    conn: &mut PgConnection,
    actor: &Actor,
    at: Option<DateTime<Utc>>,
    from: &str,
    to: &str,
    accrued_minor: i64,
    penalty_minor: i64,
    why: &str,
) -> Result<i64, AppError> {
    let by = actor.user()?.to_string();
    if accrued_minor > 0 {
        ledger::post_lines_at(
            conn,
            at,
            "interest",
            None,
            &by,
            "Interest to date",
            &[
                (from, USD, accrued_minor),
                (ledger::GL_INTEREST_EXPENSE, USD, -accrued_minor),
            ],
        )
        .await?;
    }
    if penalty_minor > 0 {
        ledger::post_lines_at(
            conn,
            at,
            "fee",
            None,
            &by,
            "Early-close penalty",
            &[
                (from, USD, -penalty_minor),
                (ledger::GL_FEE_INCOME, USD, penalty_minor),
            ],
        )
        .await?;
    }
    let balance = ledger::posted(conn, from).await?;
    if balance > 0 {
        ledger::post_lines_at(
            conn,
            at,
            "certificate",
            None,
            &by,
            &format!("Certificate {from} {why}"),
            &[(from, USD, -balance), (to, USD, balance)],
        )
        .await?;
    }
    sqlx::query(
        "UPDATE bank_accounts SET status = 'closed', dormant_since = NULL, updated_at = now()
         WHERE account_ref = $1",
    )
    .bind(from)
    .execute(&mut *conn)
    .await?;
    Ok(balance.max(0))
}

/// `POST /v1/bank-accounts/{id}/certificate/close`: close it now. Its interest to date is
/// paid in, the penalty (if any) taken, and the rest goes to `pay_to`.
async fn close_early(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    payload: Result<Json<EarlyClose>, JsonRejection>,
) -> Result<Json<Account>, AppError> {
    let scope = actor.scope()?;
    let EarlyClose { pay_to } = body(payload)?;
    let mut tx = s.db.begin().await?;
    let account = their_certificate(&mut tx, id, &scope).await?;
    let r = account.account_ref.clone();
    // Locked to the commit: its status can't change meanwhile, nor money move.
    let status: String =
        sqlx::query_scalar("SELECT status FROM bank_accounts WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    match status.as_str() {
        "active" | "pending_funding" => {}
        "frozen" => return Err(AppError::Conflict(format!("{r} is frozen"))),
        other => return Err(AppError::Conflict(format!("{r} is {other}"))),
    }
    let to = payee_deposit(&mut tx, &pay_to, &account.owner, &r).await?;
    ledger::lock(&mut tx, &[&r, &to]).await?;
    let waiting = in_flight(&mut tx, &r).await?;
    if waiting > 0 {
        return Err(AppError::Conflict(format!(
            "{r} can't close while {waiting} payment{} into it {} still on the way",
            if waiting == 1 { "" } else { "s" },
            if waiting == 1 { "is" } else { "are" }
        )));
    }
    let q = close_quote(&mut tx, &r, dates::today()).await?;
    let paid = pay_out_and_close(
        &mut tx,
        &actor,
        None,
        &r,
        &to,
        q.accrued_minor,
        q.penalty_minor,
        "closed early",
    )
    .await?;
    let penalty = if q.penalty_minor > 0 {
        format!(", after an early-close penalty of {}", usd(q.penalty_minor))
    } else {
        String::new()
    };
    audit::record(
        &mut tx,
        &actor,
        "certificate.closed",
        &format!("account {r}"),
        &format!("closed early: {} paid into {to}{penalty}", usd(paid)),
    )
    .await?;
    notices::tell(
        &mut tx,
        &account.owner,
        NoticeKind::Matured,
        Some(&r),
        None,
        &format!(
            "{r} was closed early: {} was paid into {to}{penalty}.",
            usd(paid)
        ),
    )
    .await?;
    let account = accounts::load(&mut tx, AccountFamily::Bank, id, &Scope::All).await?;
    tx.commit().await?;
    tracing::info!(id, account_ref = %r, paid, penalty = q.penalty_minor, "certificate closed early");
    Ok(Json(account))
}

// ---- Day close: notices, and maturity ----

#[derive(sqlx::FromRow)]
struct Maturing {
    account_ref: String,
    owner: String,
    matures_on: NaiveDate,
    at_maturity: String,
    pay_out_to: Option<String>,
    product_id: i64,
    product_name: String,
    version_id: i64,
}

/// The day `day` closed (its interest accrued, and paid if it ended a month): tell owners
/// whose CDs mature within [`NOTICE_DAYS`] of tomorrow, then renew or pay out the CDs
/// maturing tomorrow (or before, if a frozen one waited). Dated at `ends`, less a
/// moment. What it did, for the day's audit entry.
pub async fn day_closed(
    conn: &mut PgConnection,
    actor: &Actor,
    day: NaiveDate,
    ends: DateTime<Utc>,
) -> Result<String, AppError> {
    let tomorrow = day
        .succ_opt()
        .ok_or_else(|| AppError::Internal("a day out of range".into()))?;
    let told = tell_maturing(conn, tomorrow).await?;

    let due: Vec<Maturing> = sqlx::query_as(
        "SELECT c.account_ref, a.owner, c.matures_on, c.at_maturity, c.pay_out_to,
                p.id AS product_id, p.name AS product_name, v.id AS version_id
         FROM certificates c
         JOIN bank_accounts a ON a.account_ref = c.account_ref
         JOIN deposit_product_versions v ON v.id = a.product_version_id
         JOIN deposit_products p ON p.id = v.product_id
         WHERE c.matures_on <= $1 AND a.status = 'active'
         ORDER BY c.account_ref
         FOR UPDATE OF c, a",
    )
    .bind(tomorrow)
    .fetch_all(&mut *conn)
    .await?;
    let at = ends - chrono::Duration::microseconds(1);
    let (mut renewed, mut paid_out) = (0, 0);
    for cd in &due {
        if mature(conn, actor, cd, at).await? {
            paid_out += 1;
        } else {
            renewed += 1;
        }
    }
    Ok(format!(
        "certificates: {told} told of maturity, {renewed} renewed, {paid_out} paid out"
    ))
}

/// Tell the owner of each funded CD maturing by `tomorrow` + [`NOTICE_DAYS`], once per
/// maturity.
async fn tell_maturing(conn: &mut PgConnection, tomorrow: NaiveDate) -> Result<usize, AppError> {
    let by = tomorrow
        .checked_add_days(Days::new(NOTICE_DAYS))
        .ok_or_else(|| AppError::Internal("a day out of range".into()))?;
    let soon: Vec<(String, String, NaiveDate, String, Option<String>, i32)> = sqlx::query_as(
        "UPDATE certificates c SET notified_for = c.matures_on, updated_at = now()
         FROM bank_accounts a JOIN deposit_product_versions v ON v.id = a.product_version_id
         WHERE a.account_ref = c.account_ref AND a.status IN ('active', 'frozen')
           AND c.matures_on <= $1 AND c.notified_for IS DISTINCT FROM c.matures_on
         RETURNING c.account_ref, a.owner, c.matures_on, c.at_maturity, c.pay_out_to,
                   v.term_months",
    )
    .bind(by)
    .fetch_all(&mut *conn)
    .await?;
    for (r, owner, on, choice, to, term) in &soon {
        let then = match (choice.as_str(), to) {
            ("pay_out", Some(to)) => {
                format!("its balance will be paid into {to}, and it will close")
            }
            _ => format!("it will renew for another {}", term_label(*term)),
        };
        notices::tell(
            conn,
            owner,
            NoticeKind::Maturing,
            Some(r),
            None,
            &format!("{r} matures on {on}: {then}. You can change that on its page before then."),
        )
        .await?;
    }
    Ok(soon.len())
}

/// Renew `cd` or pay it out, as its owner chose. True if it paid out (and closed).
async fn mature(
    conn: &mut PgConnection,
    actor: &Actor,
    cd: &Maturing,
    at: DateTime<Utc>,
) -> Result<bool, AppError> {
    let r = cd.account_ref.as_str();
    // Paying out needs the deposit chosen still open, and nothing on its way in.
    let mut why_not = None;
    if cd.at_maturity == AtMaturity::PayOut.as_str() {
        match &cd.pay_out_to {
            Some(to) => match payee_deposit(conn, to, &cd.owner, r).await {
                Ok(to) => {
                    ledger::lock(conn, &[r, &to]).await?;
                    if in_flight(conn, r).await? == 0 {
                        let accrued = accrued_since_month_end(conn, r).await?;
                        let paid =
                            pay_out_and_close(conn, actor, Some(at), r, &to, accrued, 0, "matured")
                                .await?;
                        audit::record(
                            conn,
                            actor,
                            "certificate.matured",
                            &format!("account {r}"),
                            &format!("matured {}: {} paid out to {to}", cd.matures_on, usd(paid)),
                        )
                        .await?;
                        notices::tell(
                            conn,
                            &cd.owner,
                            NoticeKind::Matured,
                            Some(r),
                            None,
                            &format!(
                                "{r} matured on {}: {} was paid into {to}, and it's closed.",
                                cd.matures_on,
                                usd(paid)
                            ),
                        )
                        .await?;
                        return Ok(true);
                    }
                    why_not = Some("a payment into it was still on the way".to_string());
                }
                Err(AppError::BadRequest(_)) => {
                    why_not = Some(format!("{to} can no longer take it"));
                }
                Err(e) => return Err(e),
            },
            None => why_not = Some("no account was chosen".to_string()),
        }
    }

    // Renew: on the product's current terms if it's still offered, else on its own.
    let next: Option<(i64, Option<i32>)> = sqlx::query_as(
        "SELECT v.id, v.term_months FROM deposit_product_versions v
         JOIN deposit_products p ON p.id = v.product_id
         WHERE p.id = $1 AND p.status = 'active'
         ORDER BY v.version DESC LIMIT 1",
    )
    .bind(cd.product_id)
    .fetch_optional(&mut *conn)
    .await?;
    let (version_id, term) = match next {
        Some((id, Some(term))) => (id, term),
        _ => {
            let term: Option<i32> = sqlx::query_scalar(
                "SELECT term_months FROM deposit_product_versions WHERE id = $1",
            )
            .bind(cd.version_id)
            .fetch_one(&mut *conn)
            .await?;
            let term = term
                .ok_or_else(|| AppError::Internal(format!("{r}'s product version has no term")))?;
            (cd.version_id, term)
        }
    };
    let started = cd.matures_on;
    let matures = maturity(started, term)
        .ok_or_else(|| AppError::Internal(format!("{r}: a term out of range")))?;
    let grace_ends = started
        .checked_add_days(Days::new(GRACE_DAYS))
        .ok_or_else(|| AppError::Internal("a day out of range".into()))?;
    // What it holds as the new term begins: its interest since the last month end too.
    // That's only posted at the next one, but the old term earned it, so it isn't the
    // new term's to lose to an early-close penalty.
    let principal = ledger::posted(conn, r)
        .await?
        .checked_add(accrued_since_month_end(conn, r).await?)
        .ok_or_else(|| AppError::Internal("balance out of range".into()))?;
    if version_id != cd.version_id {
        sqlx::query(
            "UPDATE bank_accounts SET product_version_id = $2, updated_at = now()
             WHERE account_ref = $1",
        )
        .bind(r)
        .bind(version_id)
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query(
        "UPDATE certificates SET started_on = $2, matures_on = $3, principal_minor = $4,
                grace_ends = $5, renewals = renewals + 1, updated_at = now()
         WHERE account_ref = $1",
    )
    .bind(r)
    .bind(started)
    .bind(matures)
    .bind(principal.max(1))
    .bind(grace_ends)
    .execute(&mut *conn)
    .await?;
    let (apy, version): (i32, i32) =
        sqlx::query_as("SELECT apy_bps, version FROM deposit_product_versions WHERE id = $1")
            .bind(version_id)
            .fetch_one(&mut *conn)
            .await?;
    let instead = why_not
        .as_ref()
        .map(|w| format!(" It couldn't be paid out as you chose ({w}), so it renewed instead."))
        .unwrap_or_default();
    let last_free = grace_ends.pred_opt().unwrap_or(grace_ends);
    audit::record(
        conn,
        actor,
        "certificate.renewed",
        &format!("account {r}"),
        &format!(
            "matured {started}, renewed on {} v{version} ({} APY) until {matures}{}",
            cd.product_name,
            common::products::apy_label(apy),
            why_not
                .map(|w| format!(" (not paid out: {w})"))
                .unwrap_or_default()
        ),
    )
    .await?;
    notices::tell(
        conn,
        &cd.owner,
        NoticeKind::Matured,
        Some(r),
        None,
        &format!(
            "{r} matured on {started} and renewed for another {} at {} APY, until {matures}. \
             You can close it without a penalty until {last_free}.{instead}",
            term_label(term),
            common::products::apy_label(apy),
        ),
    )
    .await?;
    tracing::info!(account_ref = r, %matures, "certificate renewed");
    Ok(false)
}
