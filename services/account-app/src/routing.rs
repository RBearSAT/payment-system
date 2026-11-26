//! The Routing directory page: the Federal Reserve's list of US routing numbers and
//! their banks, which the Broker checks new US bank accounts against.
//!
//! | Method | Path                 | What                                                  |
//! |--------|----------------------|-------------------------------------------------------|
//! | GET    | `/routing`           | How much is loaded; `?number=` looks one up           |
//! | POST   | `/routing/directory` | Upload a FedACH directory file (multipart, field `file`), then back to the page |

use askama::Template;
use axum::{
    Router,
    extract::{DefaultBodyLimit, Multipart, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use common::{
    broker::BrokerError,
    routing_directory::{DirectoryStatus, RecordType, RoutingEntry},
    webapp::{AppContext, AppInfo, Notice, PageError, capitalize, render},
};
use serde::Deserialize;

/// The full directory is about 3 MB.
const MAX_UPLOAD_BYTES: usize = 32 * 1024 * 1024;

pub fn routes() -> Router<AppContext> {
    Router::new().route("/routing", get(page)).route(
        "/routing/directory",
        post(upload).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
    )
}

#[derive(Template)]
#[template(path = "routing.html")]
struct RoutingPage {
    app: &'static AppInfo,
    status: StatusView,
    notice: Option<Notice>,
    /// What was typed into the lookup box.
    number: String,
    lookup: Option<Lookup>,
}

struct StatusView {
    entries: i64,
    loaded_at: String,
    latest_change: String,
}

impl From<DirectoryStatus> for StatusView {
    fn from(s: DirectoryStatus) -> Self {
        Self {
            entries: s.entries,
            loaded_at: s
                .loaded_at
                .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_default(),
            latest_change: s
                .latest_change
                .map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_default(),
        }
    }
}

enum Lookup {
    Found(Box<EntryView>),
    /// Not in the directory (the routing number itself is shown back).
    Missing(String),
    /// Not a routing number at all: the reason.
    Invalid(String),
}

/// One directory entry, formatted for display.
struct EntryView {
    routing_number: String,
    bank_name: String,
    address: String,
    location: String,
    zip: String,
    phone: String,
    office: &'static str,
    record_type: &'static str,
    replaced: bool,
    new_routing_number: String,
    servicing_frb: String,
    change_date: String,
}

impl From<RoutingEntry> for EntryView {
    fn from(e: RoutingEntry) -> Self {
        Self {
            location: e.location(),
            office: if e.main_office {
                "Main office"
            } else {
                "Branch"
            },
            record_type: e.record_type.label(),
            replaced: e.record_type == RecordType::Replaced,
            new_routing_number: e.new_routing_number.unwrap_or_default(),
            change_date: e
                .change_date
                .map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_default(),
            routing_number: e.routing_number,
            bank_name: e.bank_name,
            address: e.address,
            zip: e.zip,
            phone: e.phone,
            servicing_frb: e.servicing_frb,
        }
    }
}

#[derive(Deserialize)]
struct PageQuery {
    number: Option<String>,
    /// After an upload: routing numbers loaded, and accounts updated.
    loaded: Option<i64>,
    updated: Option<i64>,
}

async fn page(
    State(ctx): State<AppContext>,
    Query(q): Query<PageQuery>,
) -> Result<Response, PageError> {
    let notice = q.loaded.map(|n| {
        let updated = q.updated.unwrap_or(0);
        Notice::info(format!(
            "Loaded {n} routing numbers. {updated} US account{} got a new bank name.",
            if updated == 1 { "" } else { "s" }
        ))
    });
    let number = q.number.unwrap_or_default();
    show(&ctx, notice, number).await
}

async fn show(
    ctx: &AppContext,
    notice: Option<Notice>,
    number: String,
) -> Result<Response, PageError> {
    let status = ctx.broker.routing_directory().await?;
    let digits: String = number.chars().filter(|c| !c.is_whitespace()).collect();
    let lookup = if digits.is_empty() {
        None
    } else {
        match ctx.broker.lookup_routing_number(&digits).await {
            Ok(entry) => Some(Lookup::Found(Box::new(entry.into()))),
            Err(BrokerError::NotFound) => Some(Lookup::Missing(digits)),
            Err(BrokerError::Rejected(msg)) => Some(Lookup::Invalid(capitalize(&msg))),
            Err(e) => return Err(e.into()),
        }
    };
    let code = if notice.as_ref().is_some_and(|n| n.is_error) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    let page = render(RoutingPage {
        app: ctx.app,
        status: status.into(),
        notice,
        number,
        lookup,
    })?;
    Ok((code, page).into_response())
}

async fn upload(
    State(ctx): State<AppContext>,
    multipart: Result<Multipart, axum::extract::multipart::MultipartRejection>,
) -> Result<Response, PageError> {
    let file = match read_file(multipart).await {
        Ok(file) => file,
        Err(msg) => return show(&ctx, Some(Notice::error(msg)), String::new()).await,
    };
    match ctx.broker.load_routing_directory(file).await {
        Ok(done) => Ok(Redirect::to(&format!(
            "/routing?loaded={}&updated={}",
            done.entries, done.accounts_updated
        ))
        .into_response()),
        // Not a valid directory file: say why; the old directory is still in place.
        Err(BrokerError::Rejected(msg)) => {
            let msg = format!(
                "The file wasn't loaded (the directory is unchanged): {}.",
                msg.trim_end_matches('.')
            );
            show(&ctx, Some(Notice::error(msg)), String::new()).await
        }
        Err(e) => Err(e.into()),
    }
}

/// The bytes of the form's `file` field.
async fn read_file(
    multipart: Result<Multipart, axum::extract::multipart::MultipartRejection>,
) -> Result<Vec<u8>, String> {
    let too_big = || {
        format!(
            "The file is too big (at most {} MB).",
            MAX_UPLOAD_BYTES >> 20
        )
    };
    let mut multipart = multipart.map_err(|_| "Choose a file to upload.".to_string())?;
    while let Some(field) = multipart.next_field().await.map_err(|_| too_big())? {
        if field.name() == Some("file") {
            let bytes = field.bytes().await.map_err(|_| too_big())?;
            if bytes.is_empty() {
                return Err("Choose a file to upload.".into());
            }
            return Ok(bytes.to_vec());
        }
    }
    Err("Choose a file to upload.".into())
}
