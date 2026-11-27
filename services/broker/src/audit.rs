//! The audit log: who changed what, and when.
//!
//! Every change the Broker makes (opening or changing an account, creating or changing
//! an instruction, claiming, writing or releasing a settlement batch) adds a row with
//! [`record`], inside the same transaction as the change, so there's never a change
//! without its row or a row without its change. The Broker's database role may only add
//! and read these rows: not change or delete them.
//!
//! `GET /audit?limit=&actor=` lists the newest first, for the web apps (the Money hub's
//! Activity page).

use axum::{
    Json, Router,
    extract::{Query, State},
    middleware,
    routing::get,
};
use chrono::{DateTime, Utc};
use common::{broker::AuditEntry, users::valid_name};
use serde::Deserialize;
use sqlx::PgConnection;

use crate::{
    AppState,
    auth::{self, Actor},
    error::AppError,
};

/// Add a row for a change `actor` just made (in the caller's transaction). `detail` is
/// shown as-is, so it must never include account numbers or other sealed details.
pub async fn record(
    conn: &mut PgConnection,
    actor: &Actor,
    action: &str,
    target: &str,
    detail: &str,
) -> Result<(), AppError> {
    let user = actor.user()?;
    // Only an active user may change anything. With an identity token, Identity checked
    // that when it signed it (at most a minute ago; a component asks again every 10 s).
    // Without one, the Broker's own users table decides: FOR SHARE holds the row until the
    // change commits, so they can't be disabled halfway through it.
    if !actor.verified {
        let active: Option<bool> =
            sqlx::query_scalar("SELECT active FROM users WHERE name = $1 FOR SHARE")
                .bind(user)
                .fetch_optional(&mut *conn)
                .await?;
        if active != Some(true) {
            tracing::warn!(user, action, "refused: not an active user");
            return Err(AppError::Forbidden(format!("{user} isn't an active user")));
        }
    }
    sqlx::query(
        "INSERT INTO audit_log (actor, via, action, target, detail) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(user)
    .bind(actor.caller.via())
    .bind(action)
    .bind(target)
    .bind(detail)
    .execute(conn)
    .await?;
    tracing::info!(user, action, target, detail, "audit");
    Ok(())
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/audit", get(list))
        .route_layer(middleware::from_fn_with_state(state, auth::apps_only))
}

#[derive(Deserialize)]
struct ListParams {
    limit: Option<i64>,
    actor: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    at: DateTime<Utc>,
    actor: String,
    via: String,
    action: String,
    target: String,
    detail: String,
}

async fn list(
    State(s): State<AppState>,
    Query(p): Query<ListParams>,
) -> Result<Json<Vec<AuditEntry>>, AppError> {
    let limit = p.limit.unwrap_or(100).clamp(1, 500);
    let actor = p.actor.filter(|a| !a.is_empty());
    if actor.as_deref().is_some_and(|a| !valid_name(a)) {
        return Err(AppError::BadRequest("actor isn't a valid user name".into()));
    }
    let rows = sqlx::query_as::<_, Row>(
        "SELECT id, at, actor, via, action, target, detail FROM audit_log
         WHERE $1::text IS NULL OR actor = $1
         ORDER BY id DESC
         LIMIT $2",
    )
    .bind(actor)
    .bind(limit)
    .fetch_all(&s.db)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| AuditEntry {
                id: r.id,
                at: r.at,
                actor: r.actor,
                via: r.via,
                action: r.action,
                target: r.target,
                detail: r.detail,
            })
            .collect(),
    ))
}
