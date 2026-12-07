//! Dormant deposits (`common::accounts::DORMANT_AFTER_MONTHS`):
//!
//! | Method | Path                                  | What                                       |
//! |--------|---------------------------------------|--------------------------------------------|
//! | POST   | `/v1/bank-accounts/{id}/reactivate`   | Wake a dormant deposit (its owner, admins)  |
//!
//! As it closes the days (`deposit_days::run`) the Broker also makes dormant every active
//! deposit last used more than [`DORMANT_AFTER_MONTHS`] before today: see the
//! `deposit_last_used` function in the migration for what counts as using it (the Bank's
//! own interest and fees don't). A dormant deposit takes money in and earns interest,
//! but pays nothing out (`account_checks`) until it's reactivated, which counts as using
//! it: the months start again from that day.

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    middleware,
    routing::post,
};
use chrono::NaiveDate;
use common::{
    accounts::{Account, AccountFamily, AccountKind, AccountStatus, DORMANT_AFTER_MONTHS},
    dates,
};

use common::notices::NoticeKind;

use crate::{
    AppState, accounts, audit,
    auth::{self, Actor, Scope},
    error::AppError,
    notices,
};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/bank-accounts/{id}/reactivate", post(reactivate))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

/// Make dormant every active deposit unused since before `today` less
/// [`DORMANT_AFTER_MONTHS`], each in the audit log as done by `actor` (the Broker).
/// Returns the accounts it made dormant.
pub async fn sweep(s: &AppState, actor: &Actor, today: NaiveDate) -> Result<Vec<String>, AppError> {
    let mut tx = s.db.begin().await?;
    let rows: Vec<(String, Option<NaiveDate>, String)> = sqlx::query_as(
        "UPDATE bank_accounts a SET status = 'dormant', dormant_since = $1, updated_at = now()
         WHERE a.kind = 'deposit' AND a.status = 'active'
           -- A certificate of deposit is left alone for its term: it isn't idle.
           AND NOT EXISTS (SELECT 1 FROM certificates c WHERE c.account_ref = a.account_ref)
           AND deposit_last_used(a.account_ref, a.created_at, a.reactivated_on)
               < ($1::date - make_interval(months => $2))::date
         RETURNING a.account_ref, deposit_last_used(a.account_ref, a.created_at, a.reactivated_on),
                   a.owner",
    )
    .bind(today)
    .bind(i32::try_from(DORMANT_AFTER_MONTHS).unwrap_or(i32::MAX))
    .fetch_all(&mut *tx)
    .await?;
    for (account_ref, last, owner) in &rows {
        let since = last
            .map(|d| d.to_string())
            .unwrap_or_else(|| "never".into());
        audit::record(
            &mut tx,
            actor,
            "account.dormant",
            &format!("account {account_ref}"),
            &format!("now dormant: last used {since}, more than {DORMANT_AFTER_MONTHS} months ago"),
        )
        .await?;
        notices::tell(
            &mut tx,
            owner,
            NoticeKind::Dormant,
            Some(account_ref),
            None,
            &format!(
                "{account_ref} is now dormant: it hasn't been used since {since}. It still receives money and earns interest, but pays nothing out until you reactivate it."
            ),
        )
        .await?;
    }
    tx.commit().await?;
    if !rows.is_empty() {
        tracing::info!(count = rows.len(), "deposits made dormant");
    }
    Ok(rows.into_iter().map(|(r, _, _)| r).collect())
}

/// Reactivate a dormant deposit: its owner (or an admin). 404 if it isn't theirs, 409 if
/// it isn't dormant.
async fn reactivate(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<Json<Account>, AppError> {
    let scope = actor.scope()?;
    let mut tx = s.db.begin().await?;
    let account = accounts::load(&mut tx, AccountFamily::Bank, id, &scope).await?;
    if account.kind != AccountKind::Deposit || account.status != AccountStatus::Dormant {
        return Err(AppError::Conflict(format!(
            "{} is {}, not dormant: there's nothing to reactivate",
            account.account_ref, account.status
        )));
    }
    let today = dates::today();
    let updated: Option<String> = sqlx::query_scalar(
        "UPDATE bank_accounts SET status = 'active', dormant_since = NULL, reactivated_on = $2,
                updated_at = now()
         WHERE id = $1 AND status = 'dormant'
         RETURNING account_ref",
    )
    .bind(id)
    .bind(today)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(account_ref) = updated else {
        // Someone else changed it in between (an admin froze or closed it).
        return Err(AppError::Conflict(format!(
            "{} is no longer dormant",
            account.account_ref
        )));
    };
    audit::record(
        &mut tx,
        &actor,
        "account.reactivated",
        &format!("account {account_ref}"),
        &format!("active again from {today}"),
    )
    .await?;
    notices::tell(
        &mut tx,
        &account.owner,
        NoticeKind::Reactivated,
        Some(&account_ref),
        None,
        &format!("{account_ref} is active again: it can pay out as before."),
    )
    .await?;
    let account = accounts::load(&mut tx, AccountFamily::Bank, id, &Scope::All).await?;
    tx.commit().await?;
    tracing::info!(id, account_ref = %account.account_ref, "deposit reactivated");
    Ok(Json(account))
}
