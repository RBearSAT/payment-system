//! The audit log: who changed what, and when.
//!
//! Every change the Broker makes (opening or changing an account, creating or changing
//! an instruction, claiming, writing or releasing a settlement batch) adds a row with
//! [`record`], inside the same transaction as the change, so there's never a change
//! without its row or a row without its change. The Broker's database role may only add
//! and read these rows: not change or delete them.
//!
//! `GET /audit?limit=&actor=` lists the newest first, for Money (`MONEY_TOKEN`; the hub's
//! Activity page). An admin sees everyone's; a user only their own (asking for someone
//! else's is 403).

use axum::{
    Extension, Json, Router,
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
    auth::{self, Actor, Scope},
    error::AppError,
};

/// Add a row for a change `actor` just made (in the caller's transaction). `detail` is
/// shown as-is, so it must never include account numbers or other sealed details. The
/// row keeps the request's ID ([`common::request_id`]), to find its log lines.
pub async fn record(
    conn: &mut PgConnection,
    actor: &Actor,
    action: &str,
    target: &str,
    detail: &str,
) -> Result<(), AppError> {
    // Only an active user may change anything: Identity checked that when it signed
    // their token, which lasts at most a minute. A component asks Identity on every request.
    let user = actor.user()?;
    sqlx::query(
        "INSERT INTO audit_log (actor, via, action, target, detail, request_id)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(user)
    .bind(actor.caller.via())
    .bind(action)
    .bind(target)
    .bind(detail)
    .bind(common::request_id::current().as_deref())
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
    request_id: Option<String>,
}

async fn list(
    State(s): State<AppState>,
    Extension(who): Extension<Actor>,
    Query(p): Query<ListParams>,
) -> Result<Json<Vec<AuditEntry>>, AppError> {
    let limit = p.limit.unwrap_or(100).clamp(1, 500);
    let mut actor = p.actor.filter(|a| !a.is_empty());
    if actor.as_deref().is_some_and(|a| !valid_name(a)) {
        return Err(AppError::BadRequest("actor isn't a valid user name".into()));
    }
    if let Scope::Own(me) = who.scope()? {
        match actor.as_deref() {
            Some(a) if a != &*me => {
                return Err(AppError::Forbidden(
                    "only admins may see what someone else did".into(),
                ));
            }
            _ => actor = Some(me.to_string()),
        }
    }
    let rows = sqlx::query_as::<_, Row>(
        "SELECT id, at, actor, via, action, target, detail, request_id FROM audit_log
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
                request_id: r.request_id,
            })
            .collect(),
    ))
}
