//! The Activity page (`GET /activity`): the Broker's audit log, newest first. Who did
//! what, from which app, and when; `?actor=<name>` shows one person's changes.

use askama::Template;
use axum::{
    Router,
    extract::{Query, State},
    response::Html,
    routing::get,
};
use common::{
    broker::AuditEntry,
    users::valid_name,
    webapp::{AppContext, AppInfo, PageError, render},
};
use serde::Deserialize;

pub fn routes() -> Router<AppContext> {
    Router::new().route("/activity", get(page))
}

#[derive(Deserialize)]
struct Params {
    actor: Option<String>,
}

#[derive(Template)]
#[template(path = "activity.html")]
struct ActivityPage {
    app: &'static AppInfo,
    actor: Option<String>,
    rows: Vec<Row>,
}

struct Row {
    at: String,
    actor: String,
    via: String,
    action: String,
    target: String,
    detail: String,
}

const SHOWN: i64 = 200;

async fn page(
    State(ctx): State<AppContext>,
    Query(p): Query<Params>,
) -> Result<Html<String>, PageError> {
    let actor = p.actor.filter(|a| !a.is_empty());
    if actor.as_deref().is_some_and(|a| !valid_name(a)) {
        return Err(PageError::BadRequest("That isn't a user name.".into()));
    }
    let entries = ctx.broker.audit(actor.as_deref(), SHOWN).await?;
    render(ActivityPage {
        app: ctx.app,
        actor,
        rows: entries.into_iter().map(row).collect(),
    })
}

fn row(e: AuditEntry) -> Row {
    Row {
        at: e.at.format("%Y-%m-%d %H:%M:%S").to_string(),
        actor: e.actor,
        via: e.via,
        action: e.action,
        target: e.target,
        detail: e.detail,
    }
}
