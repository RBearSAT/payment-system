//! The JSON API every web app serves for the React frontend (`frontend/`), at
//! `{base}/api/…`, next to its pages.
//!
//! It runs on the same session as the pages (the `__Host-session` cookie, checked with
//! Identity) and does what they do, as the person signed in, but it answers in JSON:
//!
//! - Without a session it's `401` with an [`ApiErrorBody`] (`error: "sign_in"`), not a
//!   redirect: the frontend sends the browser to sign in and back.
//! - Every error is an [`ApiErrorBody`], with the same words the error pages use.
//! - Nothing is kept by the browser (`Cache-Control: no-store`): it's someone's data.
//! - A write (anything but GET, HEAD, OPTIONS) must be `Content-Type: application/json`
//!   and must come from the Bank's own pages ([`webapp::is_cross_origin`]). A plain HTML
//!   form on another site can send neither, so this is a second guard against cross-site
//!   requests, on top of the first. Both are checked before the session, so nothing about
//!   it is asked of Identity.
//!
//! Every app gets `GET {base}/api/app` (its header: name, theme, links, who's signed in)
//! and `GET {base}/api/connectivity` (its live check, [`Connectivity`]) for free; an app adds its own endpoints by passing a router to
//! [`webapp::run_with_api`], with paths relative to `{base}/api`.
//!
//! The types the frontend reads derive `ts_rs::TS`: `cargo test` writes them as
//! TypeScript to `frontend/src/api/generated/` (see `.cargo/config.toml`), and CI checks
//! the committed files are current.

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use tracing::Instrument;
use ts_rs::TS;

use crate::{
    broker::BrokerError,
    session::{self, Checked},
    users::{self, Role},
    webapp::{self, AppContext, PageError},
};

/// What every API error looks like.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ApiErrorBody {
    /// What went wrong, for code: `sign_in`, `not_found`, `bad_request`, `forbidden`,
    /// `admins_only`, `identity_unavailable`, `unavailable`, `too_many_attempts`,
    /// `json_only`, `method_not_allowed`, `too_large` or `internal`.
    pub error: String,
    /// A heading for people ("Can't do that").
    pub title: String,
    /// A sentence for people.
    pub message: String,
}

/// Returned by API handlers; becomes an [`ApiErrorBody`] with the right status.
#[derive(Debug)]
pub enum ApiError {
    /// No session, or one that's over.
    SignIn,
    /// A write that isn't JSON.
    JsonOnly,
    /// A path that exists, but not for this method.
    MethodNotAllowed,
    /// Everything a page can fail with, answered in JSON.
    Page(PageError),
}

impl From<PageError> for ApiError {
    fn from(e: PageError) -> Self {
        Self::Page(e)
    }
}

impl From<BrokerError> for ApiError {
    fn from(e: BrokerError) -> Self {
        Self::Page(e.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, error, title, message) = match self {
            Self::SignIn => (
                StatusCode::UNAUTHORIZED,
                "sign_in",
                "Signed out",
                "Sign in to go on.".to_string(),
            ),
            Self::JsonOnly => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "json_only",
                "Not JSON",
                "Send this as application/json.".to_string(),
            ),
            Self::MethodNotAllowed => (
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "Can't do that",
                "That isn't something this address does.".to_string(),
            ),
            Self::Page(e) => {
                let d = e.describe();
                (d.status, d.code, d.title, d.message)
            }
        };
        let body = ApiErrorBody {
            error: error.into(),
            title: title.into(),
            message,
        };
        let mut response = (status, Json(body)).into_response();
        if status == StatusCode::TOO_MANY_REQUESTS {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
        }
        response
    }
}

/// A link in an app's header.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct HeaderLink {
    pub label: String,
    /// The whole path, base included.
    pub href: String,
}

/// `GET {base}/api/app`: what the frontend needs to draw an app's header, the same one
/// its pages have.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct AppHeader {
    /// "Money".
    pub name: String,
    /// Its colour theme: the page's body gets the class `theme-{slug}`.
    pub slug: String,
    /// "/money": every page and API is under it.
    pub base: String,
    /// What it's for, in a sentence.
    pub description: String,
    /// Its own links; the frontend adds Connectivity, Your account and Sign out.
    pub nav: Vec<HeaderLink>,
    /// Who is signed in.
    pub user: String,
    pub is_admin: bool,
}

pub(crate) async fn app_header(State(ctx): State<AppContext>) -> Json<AppHeader> {
    let app = ctx.app;
    Json(AppHeader {
        name: app.name.into(),
        slug: app.slug.into(),
        base: app.base.into(),
        description: app.description.into(),
        nav: app
            .nav
            .iter()
            .filter(|l| !l.admin_only || users::acting_is_admin())
            .map(|l| HeaderLink {
                label: l.label.into(),
                href: format!("{}{}", app.base, l.href),
            })
            .collect(),
        user: users::acting_user()
            .map(|u| u.to_string())
            .unwrap_or_default(),
        is_admin: users::acting_is_admin(),
    })
}

/// `GET {base}/api/connectivity`: the app's live check of every hop it depends on (app →
/// Broker → database), as its Connectivity page shows it. Everyone sees which hops are up;
/// where they run, their versions, timings and errors are for admins (null for others).
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Connectivity {
    pub app: AppHop,
    pub broker: BrokerHop,
    pub database: DatabaseHop,
    /// "2026-11-29 14:03:12 UTC".
    pub checked_at: String,
}

impl Connectivity {
    /// The check without its details: only which hops are up.
    pub(crate) fn without_details(self) -> Self {
        Self {
            app: AppHop {
                name: self.app.name,
                hostname: None,
                version: None,
            },
            broker: BrokerHop {
                url: None,
                reachable: self.broker.reachable,
                hostname: None,
                version: None,
                latency_ms: None,
                error: None,
            },
            database: DatabaseHop {
                state: self.database.state,
                target: None,
                server_version: None,
                latency_ms: None,
                error: None,
            },
            checked_at: self.checked_at,
        }
    }
}

/// This app: if it answered, it's up.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct AppHop {
    pub name: String,
    /// Its pod name in Kubernetes.
    pub hostname: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct BrokerHop {
    /// Where this app reaches it.
    pub url: Option<String>,
    pub reachable: bool,
    /// What it says about itself, when it answered.
    pub hostname: Option<String>,
    pub version: Option<String>,
    /// The round trip app → Broker → database → back.
    pub latency_ms: Option<f64>,
    pub error: Option<String>,
}

/// The database, as the Broker sees it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct DatabaseHop {
    /// "ok", "down", or "unknown" (the Broker didn't answer).
    pub state: String,
    /// "db:5432/payments", when the Broker answered.
    pub target: Option<String>,
    pub server_version: Option<String>,
    pub latency_ms: Option<f64>,
    pub error: Option<String>,
}

/// A write from the frontend that went through: what to say about it, and the record
/// it was about.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Done {
    /// "Account EXT-00000012 opened."
    pub message: String,
    pub id: String,
}

/// The Bank's `GET /api/home`: its home page, one card per function the person may use,
/// each with its health and headline numbers.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Home {
    pub user: String,
    pub is_admin: bool,
    pub cards: Vec<HomeCard>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct HomeCard {
    pub name: String,
    /// Its theme: `theme-{slug}`.
    pub slug: String,
    pub href: String,
    pub description: String,
    pub up: bool,
    /// "Up · 3 ms" or "Not responding".
    pub health: String,
    /// Its headline numbers (none when it's down or has none).
    pub lines: Vec<crate::webapp::HomeLine>,
    pub links: Vec<HeaderLink>,
}

/// The Bank's `GET /api/shell`: who is signed in, and the functions they may use (the
/// home page's cards).
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Shell {
    pub user: String,
    pub is_admin: bool,
    pub functions: Vec<ShellFunction>,
}

/// One function on the Bank, as the home page shows it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ShellFunction {
    pub name: String,
    /// Its colour theme.
    pub slug: String,
    /// Its home page.
    pub href: String,
    pub description: String,
    pub links: Vec<HeaderLink>,
}

// ---- The checks every API request goes through, outermost first ----

/// No browser keeps an answer: it's someone's data.
pub async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The status of an answer the framework wrote itself, if that's what this is: an error in
/// plain text, which none of our handlers send. That's what a body, path or query a
/// handler couldn't take gets, and its text names Rust types and parser positions, and
/// can quote what was sent.
pub fn framework_error(response: &Response) -> Option<StatusCode> {
    let status = response.status();
    let plain = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"text/plain"));
    ((status.is_client_error() || status.is_server_error()) && plain).then_some(status)
}

/// Every error is one of ours: the framework's own are answered in our words instead
/// (see [`framework_error`]). Only the status and path are logged, as the text can quote
/// what was sent.
pub async fn own_errors(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let response = next.run(request).await;
    match framework_error(&response) {
        Some(status) => {
            tracing::warn!(%path, status = status.as_u16(), "request not understood");
            ApiError::from(PageError::from_framework(status)).into_response()
        }
        None => response,
    }
}

fn is_write(method: &Method) -> bool {
    session::is_write(method)
}

/// A write not shown to come from our own pages is refused, as for forms.
pub async fn same_origin(request: Request, next: Next) -> Response {
    if is_write(request.method()) && webapp::is_cross_origin(request.headers()) {
        tracing::warn!(path = %request.uri().path(), "cross-site API request refused");
        return ApiError::Page(PageError::Forbidden).into_response();
    }
    next.run(request).await
}

/// A write must be JSON: no HTML form can send that.
pub async fn json_writes(request: Request, next: Next) -> Response {
    if is_write(request.method()) && !is_json(request.headers()) {
        return ApiError::JsonOnly.into_response();
    }
    next.run(request).await
}

fn is_json(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
}

/// Only with a good session, as that person, like the pages; but a `401`, not a
/// redirect, without one.
pub(crate) async fn require_session(
    State(ctx): State<AppContext>,
    request: Request,
    next: Next,
) -> Response {
    // A read may use a remembered answer. A change asks Identity again, so a session
    // that has ended is not carried out from the cache.
    let checked = match session::cookie_token(request.headers()) {
        Some(token) if is_write(request.method()) => ctx.sessions().check_fresh(&token).await,
        Some(token) => ctx.sessions().check(&token).await,
        None => Checked::SignIn,
    };
    let who = match checked {
        Checked::Valid(who) => who,
        Checked::SignIn => return ApiError::SignIn.into_response(),
        Checked::Unavailable(e) => {
            tracing::error!("can't check the session: {e}");
            return ApiError::Page(PageError::IdentityUnavailable).into_response();
        }
    };
    if ctx.app.admins_only && who.role != Role::Admin {
        tracing::warn!(user = %who.user, "refused: only admins may use {}", ctx.app.name);
        return ApiError::Page(PageError::AdminsOnly).into_response();
    }
    let span = tracing::info_span!("signed_in", user = %who.user);
    users::act_as_verified(
        who.user.into(),
        who.role,
        who.token.into(),
        next.run(request).instrument(span),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_content_types() {
        let h = |v: &'static str| {
            let mut h = axum::http::HeaderMap::new();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(v));
            h
        };
        assert!(is_json(&h("application/json")));
        assert!(is_json(&h("application/json; charset=utf-8")));
        assert!(is_json(&h("Application/JSON")));
        for not in [
            "application/x-www-form-urlencoded",
            "multipart/form-data; boundary=x",
            "text/plain",
            "application/jsonp",
        ] {
            assert!(!is_json(&h(not)), "{not}");
        }
        assert!(!is_json(&axum::http::HeaderMap::new()));
    }
}
