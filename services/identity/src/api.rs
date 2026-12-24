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
//! | GET    | `/users`                            | Admins: everyone ([`Users`])              |
//! | POST   | `/users`                            | Admins: `{name, role, password, confirm_password}` → `Done` |
//! | POST   | `/users/{id}`                       | Admins: `{to}`: `admin`, `user`, `disable` or `enable` → `Done` |
//! | POST   | `/users/{id}/password`              | Admins: `{password, confirm_password}`; their sessions end → `Done` |
//! | POST   | `/users/{id}/setup-code`            | Admins, not for themselves: reset their authenticator; their sessions end → `Done` with the new setup code |
//! | POST   | `/account/recovery-codes`           | `{code}` from your app → [`RecoveryCodes`], the old ones gone |
//!
//! Like every app's API: without a session it's a 401 (not a redirect to sign-in), a
//! write must be JSON from this site, and no answer is kept by the browser.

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
    webapp::{NOT_UNDERSTOOD, PageError as Common},
};
use serde::Serialize;
use ts_rs::TS;

use crate::{
    AppState, mfa, sessions,
    web::{
        self, Browser, ChangeForm, CodeForm, Me, NewUserForm, PageError, PasswordForm, ResetForm,
    },
};

pub fn routes(state: AppState) -> Router<AppState> {
    let admins = Router::new()
        .route("/users", get(users).post(add_user))
        .route("/users/{id}", post(change_user))
        .route("/users/{id}/password", post(reset_password))
        .route("/users/{id}/setup-code", post(setup_code))
        .route_layer(middleware::from_fn(require_admin));
    Router::new()
        .route("/app", get(app))
        .route("/account", get(account))
        .route("/account/password", post(change_password))
        .route("/account/sessions/{id}/end", post(end_session))
        .route("/account/sign-out-everywhere", post(sign_out_everywhere))
        .route("/account/recovery-codes", post(recovery_codes))
        .merge(admins)
        .route_layer(middleware::from_fn_with_state(state, require_session))
        .fallback(|| async { ApiError::Page(Common::NotFound) })
        .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
        .layer(middleware::from_fn(webapi::json_writes))
        .layer(middleware::from_fn(webapi::same_origin))
        .layer(middleware::from_fn(webapi::own_errors))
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
            PageError::NotUnderstood => Common::BadRequest(NOT_UNDERSTOOD.into()),
            PageError::TooLarge => Common::TooLarge,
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

/// Only admins, checked before the request is read: anyone else gets the same 403 whatever
/// they sent. The handlers check again, so one can't be opened up by a routing mistake.
async fn require_admin(
    Extension(Me(me)): Extension<Me>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    admin(&me)?;
    Ok(next.run(request).await)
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
    /// When your authenticator app was set up (UTC), or "" if it isn't.
    pub authenticator_since: String,
    /// How many unused recovery codes you have.
    pub recovery_codes_left: i32,
}

/// `POST /identity/api/account/recovery-codes`: shown this once.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct RecoveryCodes {
    pub message: String,
    pub codes: Vec<String>,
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
    let (since, left) = {
        let mut conn = s.db.acquire().await.map_err(PageError::from)?;
        let since: Option<chrono::DateTime<chrono::Utc>> =
            sqlx::query_scalar("SELECT totp_since FROM users WHERE id = $1")
                .bind(me.user_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(PageError::from)?
                .flatten();
        let left = mfa::recovery_left(&mut conn, me.user_id)
            .await
            .map_err(PageError::from)?;
        (since, left)
    };
    Ok(Json(YourAccount {
        user: me.user.clone(),
        role: me.role.to_string(),
        expires: web::utc(me.expires_at),
        sessions,
        min_len: MIN_PASSWORD_LEN as i32,
        authenticator_since: since.map(web::utc).unwrap_or_default(),
        recovery_codes_left: i32::try_from(left).unwrap_or(i32::MAX),
    }))
}

async fn recovery_codes(
    State(s): State<AppState>,
    Extension(Me(me)): Extension<Me>,
    Extension(Browser(ip)): Extension<Browser>,
    Json(form): Json<CodeForm>,
) -> Result<Json<RecoveryCodes>, ApiError> {
    match web::new_recovery_step(&s, &me, ip, form).await? {
        Ok(codes) => Ok(Json(RecoveryCodes {
            message: "New recovery codes: keep them somewhere safe. They won't be shown again, and your old ones no longer work.".into(),
            codes: codes.iter().map(|c| c.to_string()).collect(),
        })),
        Err(why) => Err(ApiError::Page(Common::BadRequest(why))),
    }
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
    // Someone else's is as missing as one that doesn't exist, or is already over.
    if !sessions::end_one(&s.db, me.user_id, &me.user, id)
        .await
        .map_err(PageError::from)?
    {
        return Err(ApiError::Page(Common::NotFound));
    }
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

// ---- Users (admins) ----

/// Only admins manage users; anyone else gets the page's 403.
fn admin(me: &sessions::Session) -> Result<(), ApiError> {
    if me.role == Role::Admin {
        Ok(())
    } else {
        tracing::warn!(user = %me.user, "refused: only admins may manage users");
        Err(PageError::AdminsOnly.into())
    }
}

/// `GET /identity/api/users`: everyone who may sign in, by name.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Users {
    /// The admin asking.
    pub me: String,
    pub users: Vec<UserRow>,
    /// The shortest password allowed.
    pub min_len: i32,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct UserRow {
    pub id: String,
    pub name: String,
    /// "admin" or "user".
    pub role: String,
    /// Disabled people can't sign in.
    pub active: bool,
    /// The admin asking: they can't disable or demote themselves.
    pub is_me: bool,
    /// "2026-11-29 10:00" (UTC).
    pub created: String,
    pub password_changed: String,
    /// "set up …", "setup code until …", "setup code expired" or "not set up".
    pub authenticator: String,
}

async fn users(
    State(s): State<AppState>,
    Extension(Me(me)): Extension<Me>,
) -> Result<Json<Users>, ApiError> {
    admin(&me)?;
    let users = web::user_rows(&s, &me)
        .await?
        .into_iter()
        .map(|u| UserRow {
            id: u.id.to_string(),
            name: u.name,
            role: u.role.to_string(),
            active: u.active,
            is_me: u.is_me,
            created: u.created,
            password_changed: u.password_changed,
            authenticator: u.authenticator,
        })
        .collect();
    Ok(Json(Users {
        me: me.user.clone(),
        users,
        min_len: MIN_PASSWORD_LEN as i32,
    }))
}

/// A step's answer: done with these words, or a 400 that says why.
fn answered(
    outcome: Result<String, String>,
    words: fn(&str) -> String,
) -> Result<Json<Done>, ApiError> {
    match outcome {
        Ok(name) => Ok(done(&words(&name))),
        Err(why) => Err(ApiError::Page(Common::BadRequest(why))),
    }
}

async fn add_user(
    State(s): State<AppState>,
    Extension(Me(me)): Extension<Me>,
    Json(form): Json<NewUserForm>,
) -> Result<Json<Done>, ApiError> {
    admin(&me)?;
    answered(web::add_step(&s, &me, form).await?, str::to_string)
}

async fn change_user(
    State(s): State<AppState>,
    Extension(Me(me)): Extension<Me>,
    Path(id): Path<i64>,
    Json(form): Json<ChangeForm>,
) -> Result<Json<Done>, ApiError> {
    admin(&me)?;
    answered(web::change_step(&s, &me, id, form).await?, web::changed)
}

async fn reset_password(
    State(s): State<AppState>,
    Extension(Me(me)): Extension<Me>,
    Path(id): Path<i64>,
    Json(form): Json<ResetForm>,
) -> Result<Json<Done>, ApiError> {
    admin(&me)?;
    answered(web::reset_step(&s, &me, id, form).await?, web::password_set)
}

async fn setup_code(
    State(s): State<AppState>,
    Extension(Me(me)): Extension<Me>,
    Path(id): Path<i64>,
) -> Result<Json<Done>, ApiError> {
    admin(&me)?;
    answered(web::setup_code_step(&s, &me, id).await?, str::to_string)
}
