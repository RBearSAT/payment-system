//! Identity's JSON API for the React frontend's "Your account" page, under
//! `/identity/api` (sign-in stays a server-rendered page):
//!
//! | Method | Path                                | What                                     |
//! |--------|-------------------------------------|------------------------------------------|
//! | GET    | `/app`                              | The header ([`AppHeader`]), as any app's  |
//! | GET    | `/account`                          | Who you are and where ([`YourAccount`])   |
//! | POST   | `/account/password`                 | `{current_password, new_password, confirm_password}` → `Done` and a fresh session cookie |
//! | POST   | `/account/sessions/{id}/end`        | End one of your other sessions → `Done`   |
//! | POST   | `/account/sign-out-everywhere`      | End them all, this one too → `Done`, cookie cleared |
//!
//! Like every app's API: without a session it's a 401 (not a redirect to sign-in), a
//! write must be JSON from this site, and no answer is kept by the browser. The same
//! rules and words as the page.

use axum::{
    Extension, Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, header::SET_COOKIE},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use common::{
    session::cookie_token,
    users::{MIN_PASSWORD_LEN, Role},
    webapi::{self, ApiError, AppHeader, Done, HeaderLink},
    webapp::PageError as Common,
};
use serde::Serialize;
use ts_rs::TS;

use crate::{
    AppState, sessions,
    web::{self, Browser, Me, PageError, PasswordForm},
};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/app", get(app))
        .route("/account", get(account))
        .route("/account/password", post(change_password))
        .route("/account/sessions/{id}/end", post(end_session))
        .route("/account/sign-out-everywhere", post(sign_out_everywhere))
        .route_layer(middleware::from_fn_with_state(state, require_session))
        .fallback(|| async { ApiError::Page(Common::NotFound) })
        .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
        .layer(middleware::from_fn(webapi::json_writes))
        .layer(middleware::from_fn(webapi::same_origin))
        .layer(middleware::from_fn(webapi::no_store))
}

impl From<PageError> for ApiError {
    fn from(e: PageError) -> Self {
        ApiError::Page(match e {
            PageError::NotFound => Common::NotFound,
            PageError::Forbidden => Common::Forbidden,
            PageError::AdminsOnly => Common::AdminsOnly,
            PageError::Unavailable => {
                Common::Unavailable("Identity can't reach its database just now.".into())
            }
            PageError::Internal => Common::Internal,
        })
    }
}

/// A session, as the page's: but a 401 without one.
async fn require_session(State(s): State<AppState>, mut request: Request, next: Next) -> Response {
    let found = match cookie_token(request.headers()) {
        Some(token) => sessions::find(&s.db, &token).await,
        None => Ok(None),
    };
    match found {
        Ok(Some(session)) => {
            let span = tracing::info_span!("signed_in", user = %session.user);
            request.extensions_mut().insert(Me(session));
            use tracing::Instrument;
            next.run(request).instrument(span).await
        }
        Ok(None) => ApiError::SignIn.into_response(),
        Err(e) => {
            tracing::error!("can't check the session: {e}");
            ApiError::from(PageError::Unavailable).into_response()
        }
    }
}

async fn app(Extension(Me(me)): Extension<Me>) -> Json<AppHeader> {
    let admin = me.role == Role::Admin;
    Json(AppHeader {
        name: "Identity".into(),
        slug: "identity".into(),
        base: "/identity".into(),
        description: "Who you are: your sessions and password; for admins, everyone's.".into(),
        // The frontend adds Your account and Sign out itself.
        nav: admin
            .then(|| HeaderLink {
                label: "Users".into(),
                href: "/identity/users".into(),
            })
            .into_iter()
            .collect(),
        user: me.user.clone(),
        is_admin: admin,
    })
}

/// `GET /identity/api/account`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct YourAccount {
    pub user: String,
    /// "admin" or "user".
    pub role: String,
    /// When this session ends unless it's used (UTC).
    pub expires: String,
    pub sessions: Vec<YourSession>,
    /// The shortest new password allowed.
    pub min_len: i32,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct YourSession {
    pub id: String,
    /// This browser's: it isn't ended here (that's signing out).
    pub current: bool,
    pub started: String,
    pub last_seen: String,
    /// The address it was started from, or "unknown".
    pub from: String,
    pub browser: String,
}

async fn account(
    State(s): State<AppState>,
    Extension(Me(me)): Extension<Me>,
) -> Result<Json<YourAccount>, ApiError> {
    let sessions = web::session_rows(&s, &me)
        .await?
        .into_iter()
        .map(|r| YourSession {
            id: r.id.to_string(),
            current: r.current,
            started: r.started,
            last_seen: r.last_seen,
            from: r.from,
            browser: r.browser,
        })
        .collect();
    Ok(Json(YourAccount {
        user: me.user.clone(),
        role: me.role.to_string(),
        expires: web::utc(me.expires_at),
        sessions,
        min_len: MIN_PASSWORD_LEN as i32,
    }))
}

fn done(message: &str) -> Json<Done> {
    Json(Done {
        message: message.into(),
        id: String::new(),
    })
}

async fn change_password(
    State(s): State<AppState>,
    Extension(Me(me)): Extension<Me>,
    Extension(Browser(ip)): Extension<Browser>,
    headers: HeaderMap,
    Json(form): Json<PasswordForm>,
) -> Result<Response, ApiError> {
    match web::change_own(&s, &me, ip, &headers, form).await? {
        // Every session ended with the change; this browser gets a fresh one.
        Ok(token) => Ok((
            [(SET_COOKIE, web::set_cookie(&token))],
            done(web::PASSWORD_CHANGED),
        )
            .into_response()),
        Err(why) => Err(ApiError::Page(Common::BadRequest(why))),
    }
}

async fn end_session(
    State(s): State<AppState>,
    Extension(Me(me)): Extension<Me>,
    Path(id): Path<i64>,
) -> Result<Json<Done>, ApiError> {
    if id == me.id {
        return Err(ApiError::Page(Common::BadRequest(
            "That's this browser's session: sign out instead.".into(),
        )));
    }
    sessions::end_one(&s.db, me.user_id, &me.user, id)
        .await
        .map_err(PageError::from)?;
    Ok(done(web::SESSION_ENDED))
}

async fn sign_out_everywhere(
    State(s): State<AppState>,
    Extension(Me(me)): Extension<Me>,
) -> Result<Response, ApiError> {
    web::end_everywhere(&s, &me).await?;
    Ok((
        [(SET_COOKIE, web::clear_cookie())],
        done("Signed out everywhere."),
    )
        .into_response())
}
