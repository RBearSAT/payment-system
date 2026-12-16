//! Identity's pages and the steps behind its API, all under `/identity`:
//!
//! | Path | Who | What |
//! |---|---|---|
//! | `GET/POST /identity/sign-in` | anyone | the sign-in form; `?return=` says where to go after |
//! | `POST /identity/sign-out` | anyone | end this browser's session |
//! | `/identity/api/…` | signed in | Your account, and the admins' Users ([`crate::api`]) |
//!
//! Sign-in is the one page drawn here (the React frontend draws Your account and Users,
//! from the API); its HTML is written out in [`sign_in_html`], every value escaped. Only
//! Identity sets or clears the session cookie. Forms sent from another site are refused
//! (403).

use std::net::IpAddr;

use axum::{
    Extension, Form, Router,
    extract::{Query, Request, State},
    http::{
        HeaderMap, HeaderValue, Method, StatusCode,
        header::{LOCATION, SET_COOKIE, USER_AGENT},
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use common::{
    session::cookie_token,
    throttle::Throttle,
    users::{MAX_PASSWORD_LEN, Role, valid_name},
    webapp::{client_address, is_cross_origin},
};
use serde::Deserialize;
use std::sync::LazyLock;
use std::time::Instant;
use zeroize::Zeroizing;

use crate::{
    AppState, passwords,
    sessions::{self, COOKIE, Session},
    users::{self, Change, Refused},
};

const HOME: &str = "/identity/account";
/// Where sign-in goes when it wasn't told where (or was told somewhere it won't go).
const ELSEWHERE: &str = "/";
const SIGN_IN: &str = "/identity/sign-in";

static THROTTLE: LazyLock<Throttle> = LazyLock::new(Throttle::default);

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/identity", get(|| async { Redirect::to(HOME) }))
        .route("/identity/sign-in", get(sign_in_page).post(sign_in))
        .route("/identity/sign-out", post(sign_out))
        .nest("/identity/api", crate::api::routes(state.clone()))
        .fallback(|| async { PageError::NotFound })
        .layer(middleware::from_fn(same_origin_forms))
        .layer(middleware::from_fn_with_state(state, browser_address))
}

// ---- Cookies, addresses, where to go back to ----

pub(crate) fn set_cookie(token: &str) -> HeaderValue {
    // No Max-Age: the database says when a session ends, not the cookie.
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict"
    ))
    .expect("a token is plain ASCII")
}

pub(crate) fn clear_cookie() -> HeaderValue {
    HeaderValue::from_static(
        "__Host-session=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0",
    )
}

/// The browser's address, worked out once per request.
#[derive(Clone, Copy)]
pub(crate) struct Browser(pub(crate) Option<IpAddr>);

async fn browser_address(State(s): State<AppState>, mut request: Request, next: Next) -> Response {
    let ip = client_address(&request, s.behind_proxy);
    request.extensions_mut().insert(Browser(ip));
    next.run(request).await
}

/// Where sign-in may send a browser back to: a path on this host (one `/`, never `//` or
/// a backslash, which some browsers read as another host) under a known prefix.
/// Anything else goes to the Bank's home page.
pub fn safe_return(wanted: Option<&str>, prefixes: &[String]) -> String {
    let Some(path) = wanted else {
        return ELSEWHERE.into();
    };
    let ok = path.starts_with('/')
        && !path.starts_with("//")
        && path.len() <= 512
        && !path.contains('\\')
        && !path.chars().any(|c| c.is_control() || c.is_whitespace())
        && !path.starts_with(SIGN_IN)
        && prefixes.iter().any(|p| path.starts_with(p.as_str()));
    if ok {
        path.to_string()
    } else {
        ELSEWHERE.into()
    }
}

// ---- Middleware ----

/// The signed-in person, for handlers behind [`require_session`].
#[derive(Clone)]
pub(crate) struct Me(pub(crate) Session);

/// Refuse anything but GET / HEAD / OPTIONS unless it's shown to come from our own pages:
/// sign-in and sign-out included, which a forged form could reach without a session.
async fn same_origin_forms(request: Request, next: Next) -> Response {
    let safe = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    if !safe && is_cross_origin(request.headers()) {
        tracing::warn!(path = %request.uri().path(), "cross-site request refused");
        return PageError::Forbidden.into_response();
    }
    next.run(request).await
}

// ---- Errors ----

#[derive(Debug)]
pub(crate) enum PageError {
    NotFound,
    Forbidden,
    AdminsOnly,
    Unavailable,
    Internal,
}

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        let (status, title, message) = match self {
            Self::NotFound => (StatusCode::NOT_FOUND, "Not found", "There's no such page."),
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "Not allowed",
                "That request came from another site, or isn't allowed.",
            ),
            Self::AdminsOnly => (
                StatusCode::FORBIDDEN,
                "Admins only",
                "Only admins may manage users.",
            ),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Try again in a moment",
                "Identity can't reach its database just now.",
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                "That didn't work. It has been logged.",
            ),
        };
        let body = common::html::error_page(
            status.as_u16(),
            title,
            message,
            "users",
            Some("Identity"),
            ("/identity/account", "your account"),
        );
        (status, Html(body)).into_response()
    }
}

impl From<sqlx::Error> for PageError {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!("database: {e}");
        Self::Unavailable
    }
}

/// A one-line message at the top of a page.
pub struct Notice {
    pub text: String,
    pub is_error: bool,
}

impl Notice {
    fn info(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }
    fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }
}

/// Capitalize a lowercase message for the start of a sentence.
fn sentence(msg: &str) -> String {
    let mut c = msg.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect::<String>() + ".",
        None => String::new(),
    }
}

pub(crate) fn utc(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M").to_string()
}

// ---- Sign-in and sign-out ----

/// The sign-in page: the only page Identity draws itself (see [`common::html`]).
fn sign_in_html(back_to: &str, name: &str, notice: Option<Notice>) -> Html<String> {
    use common::html::escape;
    let notice = notice
        .map(|n| {
            format!(
                r#"<p class="notice{}" role="status">{}</p>"#,
                if n.is_error { " error" } else { "" },
                escape(&n.text)
            )
        })
        .unwrap_or_default();
    let content = format!(
        r#"<h1>Sign in</h1>
<p class="muted">Sign in once for every part of the Bank. You stay signed in until you sign out, or for 20 minutes after you last use it.</p>
{notice}
<section class="card">
  <form method="post" action="/identity/sign-in" class="form-grid">
    <input type="hidden" name="return" value="{back_to}">
    <label>Name
      <input name="name" value="{name}" maxlength="64" required autocomplete="username" autofocus>
    </label>
    <label>Password
      <input type="password" name="password" maxlength="256" required autocomplete="current-password">
    </label>
    <div class="wide"><button type="submit">Sign in</button></div>
  </form>
</section>"#,
        back_to = escape(back_to),
        name = escape(name),
    );
    Html(common::html::page(
        "Sign in",
        "users",
        Some("Identity"),
        "",
        &content,
    ))
}

#[derive(Deserialize)]
struct SignInQuery {
    #[serde(rename = "return")]
    back_to: Option<String>,
    expired: Option<String>,
    signed_out: Option<String>,
}

async fn sign_in_page(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SignInQuery>,
) -> Result<Response, PageError> {
    let back_to = safe_return(q.back_to.as_deref(), &s.return_prefixes);
    // Already signed in: carry straight on.
    if let Some(token) = cookie_token(&headers)
        && sessions::find(&s.db, &token).await?.is_some()
    {
        return Ok(Redirect::to(&back_to).into_response());
    }
    let notice = if q.expired.is_some() {
        Some(Notice::error(
            "Your session ended, so that wasn't done. Sign in again, then try it once more.",
        ))
    } else if q.signed_out.is_some() {
        Some(Notice::info("You're signed out."))
    } else {
        None
    };
    Ok(sign_in_html(&back_to, "", notice).into_response())
}

#[derive(Deserialize)]
struct SignInForm {
    name: String,
    password: String,
    #[serde(rename = "return", default)]
    back_to: String,
}

async fn sign_in(
    State(s): State<AppState>,
    Extension(Browser(ip)): Extension<Browser>,
    headers: HeaderMap,
    Form(form): Form<SignInForm>,
) -> Result<Response, PageError> {
    let password = Zeroizing::new(form.password);
    let back_to = safe_return(Some(&form.back_to), &s.return_prefixes);
    let again = |status: StatusCode, text: &str, name: &str| -> Result<Response, PageError> {
        let page = sign_in_html(&back_to, name, Some(Notice::error(text)));
        Ok((status, page).into_response())
    };
    let wrong = "That name and password don't match an active user.";
    // A name that can't be anyone's is just wrong, and never echoed back or logged.
    if !valid_name(&form.name) || password.chars().count() > MAX_PASSWORD_LEN {
        return again(StatusCode::UNAUTHORIZED, wrong, "");
    }
    let client = ip.map_or_else(|| "unknown".to_string(), |ip| ip.to_string());
    let attempt = match THROTTLE.start(&form.name, &client, Instant::now()) {
        Ok(attempt) => attempt,
        Err(wait) => {
            tracing::warn!(user = %form.name, client, "sign-in refused: too many attempts");
            return again(
                StatusCode::TOO_MANY_REQUESTS,
                &format!(
                    "Too many sign-in attempts: try again in {} seconds.",
                    wait.as_secs().max(1)
                ),
                &form.name,
            );
        }
    };
    let found = users::for_sign_in(&s.db, &form.name).await?;
    let (hash, user) = match found {
        Some((id, hash, Some(role), active)) => (Some(hash), Some((id, role, active))),
        Some((_, hash, None, _)) => (Some(hash), None),
        None => (None, None),
    };
    let right = match passwords::verify(hash, password.to_string()).await {
        Ok(right) => right,
        Err(passwords::Busy::TooMany) => {
            return again(
                StatusCode::SERVICE_UNAVAILABLE,
                "Too many sign-ins at once: try again in a moment.",
                &form.name,
            );
        }
        Err(passwords::Busy::Failed(e)) => {
            tracing::error!("password check failed: {e}");
            return Err(PageError::Internal);
        }
    };
    let Some((user_id, _, true)) = user.filter(|_| right) else {
        tracing::warn!(user = %form.name, client, "sign-in refused");
        return again(StatusCode::UNAUTHORIZED, wrong, &form.name);
    };
    THROTTLE.succeeded(attempt);
    // A fresh token every sign-in, and the old one (if any) ended: a token planted in
    // this browser before sign-in is worth nothing after it.
    if let Some(old) = cookie_token(&headers) {
        sessions::end(&s.db, &old).await?;
    }
    let agent = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let token = sessions::start(&s.db, user_id, &form.name, Some(&client), agent).await?;
    tracing::info!(user = %form.name, client, "signed in");
    Ok(see_other(&back_to, Some(set_cookie(&token))))
}

/// 303 to `to`, setting or clearing the cookie on the way.
fn see_other(to: &str, cookie: Option<HeaderValue>) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    if let Ok(location) = HeaderValue::from_str(to) {
        response.headers_mut().insert(LOCATION, location);
    }
    if let Some(cookie) = cookie {
        response.headers_mut().insert(SET_COOKIE, cookie);
    }
    response
}

async fn sign_out(State(s): State<AppState>, headers: HeaderMap) -> Result<Response, PageError> {
    if let Some(token) = cookie_token(&headers)
        && let Some(user) = sessions::end(&s.db, &token).await?
    {
        tracing::info!(user = %user, "signed out");
    }
    Ok(see_other(
        &format!("{SIGN_IN}?signed_out=1"),
        Some(clear_cookie()),
    ))
}

// ---- Your account ----

pub(crate) struct SessionRow {
    pub(crate) id: i64,
    pub(crate) current: bool,
    pub(crate) started: String,
    pub(crate) last_seen: String,
    pub(crate) from: String,
    pub(crate) browser: String,
}

/// What the account page says once the password changed, or a session ended.
pub(crate) const PASSWORD_CHANGED: &str =
    "Password changed. Every other session has ended; this one carries on.";
pub(crate) const SESSION_ENDED: &str = "That session has ended.";

/// Where `me` is signed in, this browser's session marked.
pub(crate) async fn session_rows(s: &AppState, me: &Session) -> Result<Vec<SessionRow>, PageError> {
    Ok(sessions::list(&s.db, me.user_id)
        .await?
        .into_iter()
        .map(|l| SessionRow {
            current: l.id == me.id,
            id: l.id,
            started: utc(l.created_at),
            last_seen: utc(l.last_seen_at),
            from: l.client_ip.unwrap_or_else(|| "unknown".into()),
            browser: l.user_agent.unwrap_or_else(|| "unknown".into()),
        })
        .collect())
}

#[derive(Deserialize)]
pub(crate) struct PasswordForm {
    current_password: String,
    new_password: String,
    confirm_password: String,
}

/// Change `me`'s own password: every session ends, and this browser gets a fresh one
/// (its token, for the cookie). `Ok(Err(why))` when it's refused.
///
/// The current password is a guess like any at sign-in, so it goes through the same
/// [`THROTTLE`] (this name, from this address): a stolen session can't be used to try
/// password after password, and wrong ones here count towards sign-in's pause too. The
/// new password's rules are checked first, so a rule it breaks costs no try; only a
/// change that goes through clears the strikes.
pub(crate) async fn change_own(
    s: &AppState,
    me: &Session,
    ip: Option<IpAddr>,
    headers: &HeaderMap,
    form: PasswordForm,
) -> Result<Result<Zeroizing<String>, String>, PageError> {
    let current = Zeroizing::new(form.current_password);
    let new = Zeroizing::new(form.new_password);
    let confirm = Zeroizing::new(form.confirm_password);
    if *new != *confirm {
        return Ok(Err(
            "The new password and its confirmation don't match.".into()
        ));
    }
    if let Err(why) = common::users::check_new_password(&me.user, &new) {
        return Ok(Err(sentence(&why)));
    }
    let client = ip.map_or_else(|| "unknown".to_string(), |ip| ip.to_string());
    let attempt = match THROTTLE.start(&me.user, &client, Instant::now()) {
        Ok(attempt) => attempt,
        Err(wait) => {
            tracing::warn!(user = %me.user, client, "password change refused: too many attempts");
            return Ok(Err(format!(
                "Too many wrong passwords: try again in {} seconds.",
                wait.as_secs().max(1)
            )));
        }
    };
    match users::change_own_password(
        &s.db,
        me.user_id,
        &me.user,
        current.to_string(),
        new.to_string(),
    )
    .await
    {
        Ok(()) => {
            THROTTLE.succeeded(attempt);
            let agent = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
            let token = sessions::start(
                &s.db,
                me.user_id,
                &me.user,
                ip.map(|ip| ip.to_string()).as_deref(),
                agent,
            )
            .await?;
            Ok(Ok(token))
        }
        Err(refused) => {
            if matches!(refused, Refused::WrongPassword) {
                tracing::warn!(user = %me.user, client, "password change refused: wrong current password");
            }
            Ok(Err(refusal_notice(refused)?.text))
        }
    }
}

/// End every one of `me`'s sessions, this one too (audited).
pub(crate) async fn end_everywhere(s: &AppState, me: &Session) -> Result<(), PageError> {
    let mut tx = s.db.begin().await?;
    let ended = sessions::end_all(&mut tx, me.user_id, None).await?;
    crate::audit::record(
        &mut tx,
        &me.user,
        "session.end",
        &format!("user {}", me.user),
        &format!("signed out everywhere ({ended} sessions)"),
    )
    .await?;
    tx.commit().await?;
    tracing::info!(user = %me.user, ended, "signed out everywhere");
    Ok(())
}

/// The words for a refused change, or an error page for what isn't the person's doing.
fn refusal_notice(refused: Refused) -> Result<Notice, PageError> {
    match refused {
        Refused::Invalid(msg) | Refused::Conflict(msg) => Ok(Notice::error(sentence(&msg))),
        Refused::WrongPassword => Ok(Notice::error("The current password isn't right.")),
        Refused::NotFound => Ok(Notice::error("There's no such user.")),
        Refused::NotAdmin => Err(PageError::AdminsOnly),
        Refused::Busy(passwords::Busy::TooMany) => Ok(Notice::error(
            "Too many password checks at once: try again in a moment.",
        )),
        Refused::Busy(passwords::Busy::Failed(e)) => {
            tracing::error!("password hashing failed: {e}");
            Err(PageError::Internal)
        }
        Refused::Database(e) => Err(e.into()),
    }
}

// ---- Users (admins) ----

pub(crate) struct UserRow {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) role: Role,
    pub(crate) active: bool,
    pub(crate) is_me: bool,
    pub(crate) created: String,
    pub(crate) password_changed: String,
}

/// Everyone, by name, `me` marked.
pub(crate) async fn user_rows(s: &AppState, me: &Session) -> Result<Vec<UserRow>, PageError> {
    Ok(users::list(&s.db)
        .await
        .map_err(|e| match e {
            Refused::Database(e) => e.into(),
            _ => PageError::Internal,
        })?
        .into_iter()
        .map(|u| UserRow {
            is_me: u.name == me.user,
            id: u.id,
            role: u.role,
            active: u.active,
            created: utc(u.created_at),
            password_changed: utc(u.password_changed_at),
            name: u.name,
        })
        .collect())
}

/// What the Users page says once a change went through.
pub(crate) fn added(name: &str) -> String {
    format!("{name} added.")
}
pub(crate) fn changed(name: &str) -> String {
    format!("{name} changed.")
}
pub(crate) fn password_set(name: &str) -> String {
    format!("{name}'s password set; their sessions have ended.")
}
const PASSWORDS_DIFFER: &str = "The password and its confirmation don't match.";

#[derive(Deserialize)]
pub(crate) struct NewUserForm {
    name: String,
    role: String,
    password: String,
    confirm_password: String,
}

/// Add a user: their name, or `Err(why)` when it's refused.
pub(crate) async fn add_step(
    s: &AppState,
    me: &Session,
    form: NewUserForm,
) -> Result<Result<String, String>, PageError> {
    let password = Zeroizing::new(form.password);
    let confirm = Zeroizing::new(form.confirm_password);
    if *password != *confirm {
        return Ok(Err(PASSWORDS_DIFFER.into()));
    }
    let role = if form.role == "admin" {
        Role::Admin
    } else {
        Role::User
    };
    let name = form.name.trim();
    match users::create(&s.db, &me.user, name, role, password.to_string()).await {
        Ok(()) => Ok(Ok(name.to_string())),
        Err(refused) => Ok(Err(refusal_notice(refused)?.text)),
    }
}

#[derive(Deserialize)]
pub(crate) struct ChangeForm {
    to: String,
}

/// Change someone's role, or disable or enable them: their name, or `Err(why)`.
pub(crate) async fn change_step(
    s: &AppState,
    me: &Session,
    id: i64,
    form: ChangeForm,
) -> Result<Result<String, String>, PageError> {
    let change = match form.to.as_str() {
        "admin" => Change::MakeAdmin,
        "user" => Change::MakeUser,
        "disable" => Change::Disable,
        "enable" => Change::Enable,
        _ => return Ok(Err("That isn't a change this page makes.".into())),
    };
    match users::change(&s.db, &me.user, id, change).await {
        Ok(name) => Ok(Ok(name)),
        Err(refused) => Ok(Err(refusal_notice(refused)?.text)),
    }
}

#[derive(Deserialize)]
pub(crate) struct ResetForm {
    password: String,
    confirm_password: String,
}

/// Set someone's password (their sessions end): their name, or `Err(why)`.
pub(crate) async fn reset_step(
    s: &AppState,
    me: &Session,
    id: i64,
    form: ResetForm,
) -> Result<Result<String, String>, PageError> {
    let password = Zeroizing::new(form.password);
    let confirm = Zeroizing::new(form.confirm_password);
    if *password != *confirm {
        return Ok(Err(PASSWORDS_DIFFER.into()));
    }
    match users::reset_password(&s.db, &me.user, id, password.to_string()).await {
        Ok(name) => Ok(Ok(name)),
        Err(refused) => Ok(Err(refusal_notice(refused)?.text)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.append(*k, HeaderValue::from_static(v));
        }
        m
    }

    #[test]
    fn finds_the_session_cookie() {
        assert_eq!(
            cookie_token(&h(&[("cookie", "a=1; __Host-session=abc; b=2")])).as_deref(),
            Some("abc")
        );
        assert_eq!(
            cookie_token(&h(&[("cookie", "a=1"), ("cookie", "__Host-session=xyz")])).as_deref(),
            Some("xyz")
        );
        assert_eq!(cookie_token(&h(&[("cookie", "session=abc")])), None);
        assert_eq!(cookie_token(&h(&[])), None);
    }

    #[test]
    fn return_paths() {
        let any = vec!["/".to_string()];
        let money = vec!["/money/".to_string(), "/identity/".to_string()];
        assert_eq!(
            safe_return(Some("/money/payments?status=pending"), &any),
            "/money/payments?status=pending"
        );
        assert_eq!(
            safe_return(Some("/money/payments"), &money),
            "/money/payments"
        );
        assert_eq!(safe_return(Some("/elsewhere"), &money), ELSEWHERE);
        for bad in [
            "https://evil.example/",
            "//evil.example/",
            "/\\evil.example",
            "evil",
            "",
            "/money/a b",
            "/money/\ttab",
            "/identity/sign-in?return=/x",
        ] {
            assert_eq!(safe_return(Some(bad), &any), ELSEWHERE, "{bad:?}");
        }
        assert_eq!(safe_return(None, &any), ELSEWHERE);
        assert_eq!(
            safe_return(Some(&format!("/{}", "a".repeat(600))), &any),
            ELSEWHERE
        );
    }

    #[test]
    fn cookies() {
        let c = set_cookie("abc");
        let c = c.to_str().unwrap();
        assert!(c.starts_with("__Host-session=abc;"));
        for part in ["Path=/", "Secure", "HttpOnly", "SameSite=Strict"] {
            assert!(c.contains(part), "{part}");
        }
        assert!(!c.contains("Domain"));
        assert!(clear_cookie().to_str().unwrap().contains("Max-Age=0"));
    }
}
