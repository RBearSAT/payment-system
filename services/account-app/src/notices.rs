//! The signed-in person's notices (`common::notices`), under `/accounts/api`:
//!
//! | Method | Path               | What                                                    |
//! |--------|--------------------|---------------------------------------------------------|
//! | GET    | `/notices`         | Theirs, newest first ([`NoticeList`]), as the Notices page shows them |
//! | POST   | `/notices/read`    | `{up_to}`: what the page showed is read → [`Unread`]     |
//! | GET    | `/notices/unread`  | How many are unread ([`Unread`]): the header's badge     |
//!
//! The Broker keeps them and decides whose they are: everyone, admins too, sees only
//! their own.

use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use common::{
    dates,
    notices::{MAX_NOTICES, Notice},
    webapi::ApiError,
    webapp::{AppContext, PageError},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/notices", get(list))
        .route("/notices/read", post(mark_read))
        .route("/notices/unread", get(unread))
}

/// `GET /accounts/api/notices`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct NoticeList {
    /// Newest first, at most `limit`.
    pub notices: Vec<NoticeRow>,
    /// Unread in all (some may be older than the ones listed).
    #[ts(type = "number")]
    pub unread: i64,
    #[ts(type = "number")]
    pub limit: i64,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct NoticeRow {
    /// The notice's id, to mark it and those before it read.
    #[ts(type = "number")]
    pub id: i64,
    /// "dormant", "payment_failed", …: for the page's styling.
    pub kind: String,
    /// "Account dormant".
    pub title: String,
    pub message: String,
    /// "2026-12-06 14:30" (US Eastern).
    pub at: String,
    pub read: bool,
    /// The account it's about ("ACC-00001001"); else "".
    pub account_ref: String,
}

/// `GET /accounts/api/notices/unread`, and the answer to marking them read.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Unread {
    #[ts(type = "number")]
    pub unread: i64,
}

#[derive(Debug, Deserialize)]
pub struct ReadForm {
    pub up_to: i64,
}

impl From<Notice> for NoticeRow {
    fn from(n: Notice) -> Self {
        Self {
            id: n.id,
            kind: n.kind.as_str().to_string(),
            title: n.kind.title().to_string(),
            message: n.message,
            at: dates::eastern_time(n.created_at)
                .format("%Y-%m-%d %H:%M")
                .to_string(),
            read: n.read,
            account_ref: n.account_ref.unwrap_or_default(),
        }
    }
}

async fn list(State(ctx): State<AppContext>) -> Result<Json<NoticeList>, ApiError> {
    let got = ctx.broker.notices(MAX_NOTICES).await?;
    Ok(Json(NoticeList {
        notices: got.notices.into_iter().map(NoticeRow::from).collect(),
        unread: got.unread,
        limit: MAX_NOTICES,
    }))
}

async fn mark_read(
    State(ctx): State<AppContext>,
    Json(form): Json<ReadForm>,
) -> Result<Json<Unread>, ApiError> {
    if form.up_to < 1 {
        return Err(PageError::BadRequest("up_to must be a notice's id".into()).into());
    }
    let left = ctx.broker.mark_notices_read(form.up_to).await?;
    Ok(Json(Unread {
        unread: left.unread,
    }))
}

async fn unread(State(ctx): State<AppContext>) -> Result<Json<Unread>, ApiError> {
    let n = ctx.broker.unread_notices().await?;
    Ok(Json(Unread { unread: n.unread }))
}
