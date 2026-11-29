//! Activity: the Broker's audit log, newest first. Who did what, from which app, and
//! when; `?actor=<name>` shows one person's changes. An admin sees everyone's; a user
//! only their own (the Broker keeps to that).
//!
//! Two ways to see it, built from the same [`load`]:
//! - `GET /money/activity`: the page. The React frontend draws it (the Bank's function
//!   list names it in `[web] pages`); the askama page here stays until that's settled,
//!   so taking it off the list brings this one back.
//! - `GET /money/api/activity`: the same as JSON ([`Activity`]), for the frontend.

use askama::Template;
use axum::{
    Json, Router,
    extract::{Query, State},
    response::Html,
    routing::get,
};
use common::{
    broker::AuditEntry,
    users::valid_name,
    webapi::ApiError,
    webapp::{AppContext, AppInfo, PageError, render},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub fn routes() -> Router<AppContext> {
    Router::new().route("/activity", get(page))
}

/// Under `/money/api`.
pub fn api_routes() -> Router<AppContext> {
    Router::new().route("/activity", get(json))
}

#[derive(Deserialize)]
struct Params {
    actor: Option<String>,
}

/// `GET /money/api/activity`: the audit log as the person signed in may see it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Activity {
    /// Whose changes these are, when an admin asked for one person's.
    pub actor: Option<String>,
    /// An admin sees everyone's changes; a user only their own.
    pub admin: bool,
    /// Newest first, at most [`SHOWN`].
    pub rows: Vec<ActivityRow>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ActivityRow {
    pub id: String,
    /// When, in UTC: "2026-11-29 14:03:12".
    pub at: String,
    pub actor: String,
    /// Which part of the Bank: "web apps" or "settlement".
    pub via: String,
    /// "instruction.create".
    pub action: String,
    /// "instruction 12".
    pub target: String,
    pub detail: String,
}

/// The most entries shown at once.
pub const SHOWN: i64 = 200;

/// What the person signed in may see, for `actor` (if they asked for one person).
async fn load(ctx: &AppContext, actor: Option<String>) -> Result<Activity, PageError> {
    let actor = actor.filter(|a| !a.is_empty());
    if actor.as_deref().is_some_and(|a| !valid_name(a)) {
        return Err(PageError::BadRequest("That isn't a user name.".into()));
    }
    let admin = common::users::acting_is_admin();
    // A user's page is always their own: asking for someone else's isn't offered.
    let actor = if admin { actor } else { None };
    let entries = ctx.broker.audit(actor.as_deref(), SHOWN).await?;
    Ok(Activity {
        actor,
        admin,
        rows: entries.into_iter().map(row).collect(),
    })
}

fn row(e: AuditEntry) -> ActivityRow {
    ActivityRow {
        id: e.id.to_string(),
        at: e.at.format("%Y-%m-%d %H:%M:%S").to_string(),
        actor: e.actor,
        via: e.via,
        action: e.action,
        target: e.target,
        detail: e.detail,
    }
}

async fn json(
    State(ctx): State<AppContext>,
    Query(p): Query<Params>,
) -> Result<Json<Activity>, ApiError> {
    Ok(Json(load(&ctx, p.actor).await?))
}

#[derive(Template)]
#[template(path = "activity.html")]
struct ActivityPage {
    app: &'static AppInfo,
    actor: Option<String>,
    rows: Vec<ActivityRow>,
    admin: bool,
}

async fn page(
    State(ctx): State<AppContext>,
    Query(p): Query<Params>,
) -> Result<Html<String>, PageError> {
    let a = load(&ctx, p.actor).await?;
    render(ActivityPage {
        app: ctx.app,
        actor: a.actor,
        rows: a.rows,
        admin: a.admin,
    })
}
