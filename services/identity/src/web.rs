//! Identity's pages and the steps behind its API, all under `/identity`:
//!
//! | Path | Who | What |
//! |---|---|---|
//! | `GET/POST /identity/sign-in` | anyone | step 1, name and password; `?return=` says where to go after |
//! | `GET/POST /identity/sign-in/code` | a browser at step 2 | the code: from the app, a recovery code or a setup code |
//! | `GET/POST /identity/setup` | a browser with a right setup code | scan a new secret, then see the recovery codes |
//! | `POST /identity/sign-out` | anyone | end this browser's session |
//! | `/identity/api/…` | signed in | Your account, and the admins' Users ([`crate::api`]) |
//!
//! Signing in is drawn here (the React frontend draws Your account and Users, from the
//! API), every value escaped. Only Identity sets or clears the session cookie. Forms sent
//! from another site are refused (403).
//!
//! Signing in takes a password and then a code (`mfa.rs`), and nobody is told whether
//! the password alone was right: the first step always leads to the code page, and the
//! second answers only "signed in" or [`NO_MATCH`]. See [`sign_in`] and [`sign_in_code`].

use std::net::IpAddr;

use axum::{
    Extension, Form, Router,
    extract::{Query, Request, State},
    http::{
        HeaderMap, HeaderValue, Method, StatusCode,
        header::{CACHE_CONTROL, COOKIE as COOKIE_HEADER, LOCATION, SET_COOKIE, USER_AGENT},
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use common::{
    session::cookie_token,
    users::{MAX_PASSWORD_LEN, Role, valid_name},
    webapp::{client_address, is_cross_origin},
};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::{
    AppState,
    mfa::{self, Shape},
    passwords,
    pending::{self, Pending, Stage},
    sessions::{self, COOKIE, Session},
    users::{self, Change, Refused},
};

const HOME: &str = "/identity/account";
/// Where sign-in goes when it wasn't told where (or was told somewhere it won't go).
const ELSEWHERE: &str = "/";
const SIGN_IN: &str = "/identity/sign-in";
const SIGN_IN_CODE: &str = "/identity/sign-in/code";
const SETUP: &str = "/identity/setup";

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/identity", get(|| async { Redirect::to(HOME) }))
        .route("/identity/sign-in", get(sign_in_page).post(sign_in))
        .route("/identity/sign-in/code", get(code_page).post(sign_in_code))
        .route("/identity/setup", get(setup_page).post(setup_done))
        .route("/identity/sign-out", post(sign_out))
        .nest("/identity/api", crate::api::routes(state.clone()))
        .fallback(|| async { PageError::NotFound })
        .layer(middleware::from_fn(same_origin_forms))
        .layer(middleware::from_fn(own_errors))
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

/// [`common::webapi::own_errors`], for these pages: a form with a field missing or sent
/// twice, say.
async fn own_errors(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let response = next.run(request).await;
    let Some(status) = common::webapi::framework_error(&response) else {
        return response;
    };
    tracing::warn!(%path, status = status.as_u16(), "request not understood");
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        PageError::TooLarge
    } else if status.is_server_error() {
        PageError::Internal
    } else {
        PageError::NotUnderstood
    }
    .into_response()
}

#[derive(Debug)]
pub(crate) enum PageError {
    NotFound,
    Forbidden,
    AdminsOnly,
    /// A request the framework couldn't read (a form without its fields).
    NotUnderstood,
    TooLarge,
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
            Self::NotUnderstood => (
                StatusCode::BAD_REQUEST,
                "Can't do that",
                common::webapp::NOT_UNDERSTOOD,
            ),
            Self::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "Too large",
                "That's more than can be sent at once.",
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
    let notice = notice_html(notice);
    let content = format!(
        r#"<h1>Sign in</h1>
<p class="muted">Sign in once for every part of the Bank. You stay signed in until you sign out, or for 20 minutes after you last use it. Next, you'll be asked for the code from your authenticator app.</p>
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
    <div class="wide"><button type="submit">Next</button></div>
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
    timed_out: Option<String>,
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
    } else if q.timed_out.is_some() {
        Some(Notice::error(TIMED_OUT))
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

/// What every sign-in that doesn't go through is told, whichever part was wrong: the
/// name, the password, the code, or all of them.
const NO_MATCH: &str = "That name, password and code don't match an active user. Sign in again.";
/// For the log: the password was right at step 1, but isn't theirs any more.
const PASSWORD_SINCE: &str = "password changed or user disabled since step 1";
const SETUP_STALE: &str = "That setup code has expired or been replaced, or your password has changed. Sign in again, or ask an admin for a new code.";
const TIMED_OUT: &str = "That sign-in timed out or was already used. Sign in again.";

/// Step 1: the name and password. They're checked here (the slow check runs whatever
/// the name), but the answer isn't given: every attempt goes on to the code page, and
/// only a waiting sign-in in the database (`pending.rs`) remembers whether the password
/// was right. So a guess at a password learns nothing unless the code is right too.
async fn sign_in(
    State(s): State<AppState>,
    Extension(Browser(ip)): Extension<Browser>,
    headers: HeaderMap,
    Form(form): Form<SignInForm>,
) -> Result<Response, PageError> {
    let password = Zeroizing::new(form.password);
    let back_to = safe_return(Some(&form.back_to), &s.return_prefixes);
    let client = ip.map_or_else(|| "unknown".to_string(), |ip| ip.to_string());
    // A name that can't be anyone's is never echoed back, logged or looked up.
    let name_ok = valid_name(&form.name);
    let shown = if name_ok { form.name.as_str() } else { "" };
    // Counted now, and given back only when the whole sign-in (code too) goes through.
    // If the counters can't be kept, the attempt is refused before the password is checked.
    let attempt = match crate::limits::start(&s.db, &form.name, &client).await {
        Ok(attempt) => attempt,
        Err(crate::limits::Block::Wait(wait)) => {
            tracing::warn!(user = %shown, client, "sign-in refused: too many attempts");
            let notice = Notice::error(format!(
                "Too many sign-in attempts: try again in {} seconds.",
                wait.as_secs().max(1)
            ));
            let page = sign_in_html(&back_to, shown, Some(notice));
            return Ok((StatusCode::TOO_MANY_REQUESTS, page).into_response());
        }
        Err(crate::limits::Block::Unavailable) => return Err(PageError::Unavailable),
    };
    let (user_id, password_ok, as_of) = if name_ok && password.chars().count() <= MAX_PASSWORD_LEN {
        let found = users::for_sign_in(&s.db, &form.name).await?;
        let (hash, user) = match found {
            Some(u) => (
                Some(u.password_hash),
                Some((u.id, u.usable, u.password_changed_at)),
            ),
            None => (None, None),
        };
        let right = match passwords::verify(hash, password.to_string()).await {
            Ok(right) => right,
            Err(passwords::Busy::TooMany) => {
                let notice = Notice::error("Too many sign-ins at once: try again in a moment.");
                let page = sign_in_html(&back_to, shown, Some(notice));
                return Ok((StatusCode::SERVICE_UNAVAILABLE, page).into_response());
            }
            Err(passwords::Busy::Failed(e)) => {
                tracing::error!("password check failed: {e}");
                return Err(PageError::Internal);
            }
        };
        match user {
            Some((id, usable, as_of)) => (Some(id), right && usable, Some(as_of)),
            None => (None, false, None),
        }
    } else {
        (None, false, None)
    };
    // A test account (strictly for testing; see `identity test-account`) has no code to
    // ask for: the right password signs it in now. A wrong one goes on to the code page
    // like anyone's.
    if let (Some(user_id), true) = (user_id, password_ok)
        && users::is_test_account(&s.db, user_id).await?
    {
        crate::limits::clear(&s.db, attempt).await;
        if let Some(old) = cookie_token(&headers) {
            sessions::end(&s.db, &old).await?;
        }
        let agent = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
        let session = sessions::start(
            &s.db,
            user_id,
            shown,
            Some(&client),
            agent,
            Some("a password alone (a test account, no code)"),
            as_of,
        )
        .await?;
        let Some(session) = session else {
            tracing::warn!(user = %shown, client, why = PASSWORD_SINCE, "sign-in refused");
            return Ok(sign_in_again(
                StatusCode::UNAUTHORIZED,
                &back_to,
                shown,
                NO_MATCH,
            ));
        };
        tracing::warn!(user = %shown, client, "test account signed in without a code");
        return Ok(see_other(&back_to, &[set_cookie(&session)]));
    }
    let token = pending::create(
        &s.db,
        pending::New {
            stage: Stage::Code,
            user_id,
            name: shown,
            password_ok,
            back_to: &back_to,
            client_ip: Some(&client),
            new_secret: None,
            setup_hash: None,
            credentials_as_of: as_of,
        },
    )
    .await?;
    Ok(see_other(
        SIGN_IN_CODE,
        &[signin_cookie(&token, pending::CODE_TTL)],
    ))
}

/// The code page, the same for everyone who sent a name and password.
fn code_html(notice: Option<Notice>) -> Html<String> {
    let content = format!(
        r#"<h1>Enter your code</h1>
<p class="muted">Open your authenticator app and enter the 6-digit code it shows for Mock National Bank. If you've lost your phone, enter one of your recovery codes instead. Setting up for the first time? Enter the setup code an admin gave you.</p>
{notice}
<section class="card">
  <form method="post" action="{SIGN_IN_CODE}" class="form-grid">
    <label class="wide">Code
      <input name="code" maxlength="64" required autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" autofocus>
    </label>
    <div class="wide"><button type="submit">Sign in</button> <a href="{SIGN_IN}">Start again</a></div>
  </form>
</section>"#,
        notice = notice_html(notice),
    );
    Html(common::html::page(
        "Enter your code",
        "users",
        Some("Identity"),
        "",
        &content,
    ))
}

async fn code_page(State(s): State<AppState>, headers: HeaderMap) -> Result<Response, PageError> {
    let waiting = match cookie_named(&headers, pending::COOKIE) {
        Some(token) => pending::peek(&s.db, &token, Stage::Code).await?.is_some(),
        None => false,
    };
    if !waiting {
        return Ok(timed_out());
    }
    Ok(no_store((StatusCode::OK, code_html(None)).into_response()))
}

#[derive(Deserialize)]
pub(crate) struct CodeForm {
    code: String,
}

/// What a code turned out to be, for one person. Finding out changes nothing.
enum Factor {
    Wrong,
    /// Right for this 30-second step of their authenticator.
    Totp(i64),
    /// This unused recovery code of theirs.
    Recovery(i64),
    /// Their setup code, still good (its hash).
    Setup(Vec<u8>),
}

async fn check_factor(s: &AppState, user_id: i64, tidy: &str) -> Result<Factor, PageError> {
    let mut conn = s.db.acquire().await?;
    let Some(f) = mfa::factors(&mut conn, user_id).await? else {
        return Ok(Factor::Wrong);
    };
    Ok(match mfa::shape(tidy) {
        Shape::Totp => match f.totp_secret {
            Some(sealed) => {
                let secret = open_secret(s, user_id, &sealed)?;
                mfa::check_now(&secret, tidy).map_or(Factor::Wrong, Factor::Totp)
            }
            None => Factor::Wrong,
        },
        Shape::Long => {
            let hash = mfa::long_code_hash(tidy);
            let setup = f.setup_live
                && f.setup_code_hash
                    .as_deref()
                    .is_some_and(|h| common::server::secrets_match(&hash, h));
            if setup {
                Factor::Setup(hash)
            } else {
                match mfa::find_recovery(&mut conn, user_id, &hash).await? {
                    Some(id) => Factor::Recovery(id),
                    None => Factor::Wrong,
                }
            }
        }
        Shape::Neither => Factor::Wrong,
    })
}

pub(crate) fn open_secret(
    s: &AppState,
    user_id: i64,
    sealed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, PageError> {
    s.totp_key.open(user_id, sealed).map_err(|e| {
        tracing::error!(user_id, "{e}");
        PageError::Internal
    })
}

/// A sign-in page answer that also ends the waiting sign-in in the browser.
fn sign_in_again(status: StatusCode, back_to: &str, name: &str, text: &str) -> Response {
    let page = sign_in_html(back_to, name, Some(Notice::error(text)));
    let mut response = (status, page).into_response();
    response
        .headers_mut()
        .append(SET_COOKIE, clear_signin_cookie());
    no_store(response)
}

/// Step 2: the code. Only now is anyone told anything, and only one thing: in, or
/// [`NO_MATCH`]. The waiting sign-in is used up either way.
async fn sign_in_code(
    State(s): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CodeForm>,
) -> Result<Response, PageError> {
    let Some(token) = cookie_named(&headers, pending::COOKIE) else {
        return Ok(timed_out());
    };
    let Some(p) = pending::take(&s.db, &token, Stage::Code).await? else {
        return Ok(timed_out());
    };
    let client = p.client_ip.clone().unwrap_or_else(|| "unknown".into());
    // The code is checked whether or not the password was right, so both take as long.
    let factor = match (p.user_id, mfa::normalize(&form.code)) {
        (Some(user_id), Some(tidy)) => check_factor(&s, user_id, &tidy).await?,
        _ => Factor::Wrong,
    };
    let refuse = |why: &str| -> Result<Response, PageError> {
        tracing::warn!(user = %p.name, client, why, "sign-in refused");
        Ok(sign_in_again(
            StatusCode::UNAUTHORIZED,
            &p.back_to,
            &p.name,
            NO_MATCH,
        ))
    };
    let (Some(user_id), true, Some(as_of)) = (p.user_id, p.password_ok, p.credentials_as_of) else {
        return refuse("name or password");
    };
    // The password was right at step 1, but is it still theirs? Asked before the code is
    // used up, and again, for good, as the session starts.
    if !users::password_still(&s.db, user_id, as_of).await? {
        return refuse(PASSWORD_SINCE);
    }
    let mut conn = s.db.acquire().await?;
    let how = match factor {
        Factor::Wrong => return refuse("code"),
        Factor::Totp(step) => {
            if !mfa::use_step(&mut conn, user_id, step).await? {
                return refuse("code already used");
            }
            "an authenticator code".to_string()
        }
        Factor::Recovery(id) => match mfa::use_recovery(&mut conn, id).await? {
            Some(left) => format!("a recovery code ({left} left)"),
            None => return refuse("recovery code already used"),
        },
        Factor::Setup(setup_hash) => {
            drop(conn);
            crate::limits::forgive(&s.db, &p.name, &client).await;
            let secret = mfa::new_secret();
            let sealed = s.totp_key.seal(user_id, &secret).map_err(|e| {
                tracing::error!("{e}");
                PageError::Internal
            })?;
            let token = pending::create(
                &s.db,
                pending::New {
                    stage: Stage::Setup,
                    user_id: Some(user_id),
                    name: &p.name,
                    password_ok: true,
                    back_to: &p.back_to,
                    client_ip: p.client_ip.as_deref(),
                    new_secret: Some(&sealed),
                    setup_hash: Some(&setup_hash),
                    credentials_as_of: Some(as_of),
                },
            )
            .await?;
            tracing::info!(user = %p.name, client, "setup code accepted: setting up an authenticator");
            return Ok(see_other(
                SETUP,
                &[signin_cookie(&token, pending::SETUP_TTL)],
            ));
        }
    };
    drop(conn);
    crate::limits::forgive(&s.db, &p.name, &client).await;
    // A fresh token every sign-in, and the old one (if any) ended: a token planted in
    // this browser before sign-in is worth nothing after it.
    if let Some(old) = cookie_token(&headers) {
        sessions::end(&s.db, &old).await?;
    }
    let agent = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let session = sessions::start(
        &s.db,
        user_id,
        &p.name,
        Some(&client),
        agent,
        Some(&how),
        Some(as_of),
    )
    .await?;
    let Some(session) = session else {
        return refuse(PASSWORD_SINCE);
    };
    tracing::info!(user = %p.name, client, how, "signed in");
    Ok(see_other(
        &p.back_to,
        &[set_cookie(&session), clear_signin_cookie()],
    ))
}

// ---- Setting up an authenticator (after a right setup code) ----

fn setup_html(
    s: &AppState,
    p: &Pending,
    notice: Option<Notice>,
) -> Result<Html<String>, PageError> {
    use common::html::escape;
    let (Some(user_id), Some(sealed)) = (p.user_id, p.new_secret.as_deref()) else {
        return Err(PageError::Internal);
    };
    let secret = open_secret(s, user_id, sealed)?;
    let drawn = mfa::otpauth_url(&secret, &p.name).and_then(|url| mfa::qr_svg(&url));
    let qr = drawn.map_err(|e| {
        tracing::error!("can't draw the QR code: {e}");
        PageError::Internal
    })?;
    let content = format!(
        r#"<h1>Set up your authenticator app</h1>
<p class="muted">Signing in to the Bank takes a code from an authenticator app on your phone, as well as your password. Scan this QR code with the app, then enter the 6-digit code it shows. This page works for 10 minutes.</p>
{notice}
<section class="card">
  <div class="qr-box">{qr}</div>
  <p>Can't scan it? Add an account in the app by hand with this key: time-based, <strong>SHA-256</strong>, 6 digits, every 30 seconds.</p>
  <p class="secret">{typing}</p>
  <form method="post" action="{SETUP}" class="form-grid">
    <label class="wide">The code your app shows now
      <input name="code" maxlength="64" required inputmode="numeric" autocomplete="one-time-code" spellcheck="false" autofocus>
    </label>
    <div class="wide"><button type="submit">Finish setting up</button> <a href="{SIGN_IN}">Start again</a></div>
  </form>
</section>"#,
        notice = notice_html(notice),
        typing = escape(&mfa::secret_for_typing(&secret)),
    );
    Ok(Html(common::html::page(
        "Set up your authenticator",
        "users",
        Some("Identity"),
        "",
        &content,
    )))
}

async fn waiting_setup(s: &AppState, headers: &HeaderMap) -> Result<Option<Pending>, PageError> {
    Ok(match cookie_named(headers, pending::COOKIE) {
        Some(token) => pending::peek(&s.db, &token, Stage::Setup).await?,
        None => None,
    })
}

async fn setup_page(State(s): State<AppState>, headers: HeaderMap) -> Result<Response, PageError> {
    let Some(p) = waiting_setup(&s, &headers).await? else {
        return Ok(timed_out());
    };
    Ok(no_store(
        (StatusCode::OK, setup_html(&s, &p, None)?).into_response(),
    ))
}

/// The first code from the app: it's set up, the recovery codes are shown (once), and
/// the person is signed in.
async fn setup_done(
    State(s): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CodeForm>,
) -> Result<Response, PageError> {
    let Some(p) = waiting_setup(&s, &headers).await? else {
        return Ok(timed_out());
    };
    let (Some(user_id), Some(sealed), Some(setup_hash)) =
        (p.user_id, p.new_secret.as_deref(), p.setup_hash.as_deref())
    else {
        return Err(PageError::Internal);
    };
    // Which password this began with (none: begun before that was kept).
    let Some(as_of) = p.credentials_as_of else {
        pending::remove(&s.db, p.id).await?;
        return Ok(timed_out());
    };
    let secret = open_secret(&s, user_id, sealed)?;
    let step = mfa::normalize(&form.code).and_then(|t| mfa::check_now(&secret, &t));
    let Some(step) = step else {
        if pending::wrong_try(&s.db, p.id).await? {
            let notice = Notice::error(
                "That code isn't right. Check that the app shows Mock National Bank and your \
                 name, and that your phone's clock is right. Some apps only make SHA-1 codes \
                 whatever the QR code says: if the codes never work, try another app.",
            );
            let page = setup_html(&s, &p, Some(notice))?;
            return Ok(no_store((StatusCode::BAD_REQUEST, page).into_response()));
        }
        tracing::warn!(user = %p.name, "setup abandoned: too many wrong codes");
        return Ok(sign_in_again(
            StatusCode::UNAUTHORIZED,
            &p.back_to,
            &p.name,
            "Too many wrong codes. Sign in again with your setup code to start over.",
        ));
    };
    let mut tx = s.db.begin().await?;
    let codes = mfa::finish_setup(&mut tx, user_id, sealed, setup_hash, step, as_of).await?;
    let Some(codes) = codes else {
        drop(tx);
        pending::remove(&s.db, p.id).await?;
        return Ok(sign_in_again(
            StatusCode::UNAUTHORIZED,
            &p.back_to,
            &p.name,
            SETUP_STALE,
        ));
    };
    sqlx::query("DELETE FROM pending_sign_ins WHERE id = $1")
        .bind(p.id)
        .execute(&mut *tx)
        .await?;
    crate::audit::record(
        &mut tx,
        &p.name,
        "user.mfa",
        &format!("user {}", p.name),
        &format!(
            "set up an authenticator app; {} recovery codes",
            codes.len()
        ),
    )
    .await?;
    tx.commit().await?;
    let agent = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let session = sessions::start(
        &s.db,
        user_id,
        &p.name,
        p.client_ip.as_deref(),
        agent,
        Some("a setup code and their new authenticator"),
        Some(as_of),
    )
    .await?;
    let Some(session) = session else {
        tracing::warn!(user = %p.name, why = PASSWORD_SINCE, "sign-in refused");
        return Ok(sign_in_again(
            StatusCode::UNAUTHORIZED,
            &p.back_to,
            &p.name,
            SETUP_STALE,
        ));
    };
    tracing::info!(user = %p.name, "authenticator set up; signed in");
    let mut response = (StatusCode::OK, recovery_html(&codes, &p.back_to)).into_response();
    response
        .headers_mut()
        .append(SET_COOKIE, set_cookie(&session));
    response
        .headers_mut()
        .append(SET_COOKIE, clear_signin_cookie());
    Ok(no_store(response))
}

/// The recovery codes, shown this once.
fn recovery_html(codes: &[Zeroizing<String>], back_to: &str) -> Html<String> {
    use common::html::escape;
    let list: String = codes
        .iter()
        .map(|c| format!("<li>{}</li>", escape(c)))
        .collect();
    let content = format!(
        r#"<h1>Your recovery codes</h1>
<p class="notice" role="status">Your authenticator app is set up, and you're signed in.</p>
<section class="card">
  <p>If you lose your phone, each of these codes signs you in once, in place of the app's code. Write them down or print them, and keep them somewhere safe. <strong>They won't be shown again.</strong> You can make new ones on your account page.</p>
  <ol class="codes">{list}</ol>
  <p><a class="button" href="{back}">I've kept them: carry on</a></p>
</section>"#,
        back = escape(back_to),
    );
    Html(common::html::page(
        "Your recovery codes",
        "users",
        Some("Identity"),
        "",
        &content,
    ))
}

// ---- Cookies and answers for the two steps ----

fn cookie_named(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(COOKIE_HEADER)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(n, _)| *n == name)
        .map(|(_, value)| value.to_string())
}

fn signin_cookie(token: &str, ttl: std::time::Duration) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{}={token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={}",
        pending::COOKIE,
        ttl.as_secs()
    ))
    .expect("a token is plain ASCII")
}

fn clear_signin_cookie() -> HeaderValue {
    HeaderValue::from_static("__Host-signin=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0")
}

/// Back to the sign-in page, saying the waiting sign-in is gone.
fn timed_out() -> Response {
    see_other(&format!("{SIGN_IN}?timed_out=1"), &[clear_signin_cookie()])
}

/// Never kept by the browser or anything in between: these pages carry secrets.
fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn notice_html(notice: Option<Notice>) -> String {
    notice
        .map(|n| {
            format!(
                r#"<p class="notice{}" role="status">{}</p>"#,
                if n.is_error { " error" } else { "" },
                common::html::escape(&n.text)
            )
        })
        .unwrap_or_default()
}

/// 303 to `to`, setting or clearing cookies on the way.
fn see_other(to: &str, cookies: &[HeaderValue]) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    if let Ok(location) = HeaderValue::from_str(to) {
        response.headers_mut().insert(LOCATION, location);
    }
    for cookie in cookies {
        response.headers_mut().append(SET_COOKIE, cookie.clone());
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
        &[clear_cookie()],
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
/// limits (this name, from this address): a stolen session can't be used to try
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
    let attempt = match crate::limits::start(&s.db, &me.user, &client).await {
        Ok(attempt) => attempt,
        Err(crate::limits::Block::Wait(wait)) => {
            tracing::warn!(user = %me.user, client, "password change refused: too many attempts");
            return Ok(Err(format!(
                "Too many wrong passwords: try again in {} seconds.",
                wait.as_secs().max(1)
            )));
        }
        Err(crate::limits::Block::Unavailable) => return Err(PageError::Unavailable),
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
            crate::limits::clear(&s.db, attempt).await;
            let agent = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
            let token = sessions::start(
                &s.db,
                me.user_id,
                &me.user,
                ip.map(|ip| ip.to_string()).as_deref(),
                agent,
                None,
                None,
            )
            .await?;
            token.map(Ok).ok_or(PageError::Internal)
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
    pub(crate) authenticator: String,
}

/// Where someone's authenticator app stands, for the Users page.
fn authenticator_words(u: &users::User, now: DateTime<Utc>) -> String {
    if u.test_account {
        return "none: a test account".into();
    }
    match (u.totp_since, u.setup_code_expires) {
        (Some(since), _) => format!("set up {}", utc(since)),
        (None, Some(until)) if until > now => format!("setup code until {}", utc(until)),
        (None, Some(_)) => "setup code expired".into(),
        (None, None) => "not set up".into(),
    }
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
            authenticator: authenticator_words(&u, Utc::now()),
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
/// The setup code is in the answer (it's shown once): the admin gives it to them in
/// person, with their password.
pub(crate) fn added(name: &str, code: &str, until: &str) -> String {
    format!(
        "{name} added. Their setup code is {code}: give it to them in person. After their password, it sets up their authenticator app; it works once, until {until}."
    )
}
pub(crate) fn setup_code_issued(name: &str, code: &str, until: &str) -> String {
    format!(
        "{name}'s authenticator is reset and their sessions have ended. Their new setup code is {code}: give it to them in person. It works once, until {until}."
    )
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

/// Add a user: the words to show (with their setup code), or `Err(why)` when it's refused.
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
        Ok((code, until)) => Ok(Ok(added(name, &code, &until))),
        Err(refused) => Ok(Err(refusal_notice(refused)?.text)),
    }
}

/// Reset someone else's authenticator: the words to show (with their new setup code),
/// or `Err(why)`.
pub(crate) async fn setup_code_step(
    s: &AppState,
    me: &Session,
    id: i64,
) -> Result<Result<String, String>, PageError> {
    match users::reset_authenticator(&s.db, &me.user, id).await {
        Ok((name, (code, until))) => Ok(Ok(setup_code_issued(&name, &code, &until))),
        Err(refused) => Ok(Err(refusal_notice(refused)?.text)),
    }
}

/// New recovery codes for `me`, the old ones gone: only with a code from their app now,
/// so a borrowed session alone can't make them. Throttled like a password.
pub(crate) async fn new_recovery_step(
    s: &AppState,
    me: &Session,
    ip: Option<IpAddr>,
    form: CodeForm,
) -> Result<Result<Vec<Zeroizing<String>>, String>, PageError> {
    let client = ip.map_or_else(|| "unknown".to_string(), |ip| ip.to_string());
    let attempt = match crate::limits::start(&s.db, &me.user, &client).await {
        Ok(attempt) => attempt,
        Err(crate::limits::Block::Wait(wait)) => {
            tracing::warn!(user = %me.user, client, "recovery codes refused: too many attempts");
            return Ok(Err(format!(
                "Too many wrong codes: try again in {} seconds.",
                wait.as_secs().max(1)
            )));
        }
        Err(crate::limits::Block::Unavailable) => return Err(PageError::Unavailable),
    };
    let wrong = || {
        tracing::warn!(user = %me.user, client, "recovery codes refused: wrong code");
        Ok(Err(
            "That isn't the code your authenticator app shows now.".to_string()
        ))
    };
    let mut tx = s.db.begin().await?;
    let Some(f) = mfa::factors(&mut tx, me.user_id).await? else {
        return Err(PageError::Internal);
    };
    let Some(sealed) = f.totp_secret else {
        return wrong();
    };
    let secret = open_secret(s, me.user_id, &sealed)?;
    let Some(step) = mfa::normalize(&form.code).and_then(|t| mfa::check_now(&secret, &t)) else {
        return wrong();
    };
    if !mfa::use_step(&mut tx, me.user_id, step).await? {
        return wrong();
    }
    let codes = mfa::new_recovery_codes(&mut tx, me.user_id).await?;
    crate::audit::record(
        &mut tx,
        &me.user,
        "user.mfa",
        &format!("user {}", me.user),
        &format!(
            "{} new recovery codes; the old ones no longer work",
            codes.len()
        ),
    )
    .await?;
    tx.commit().await?;
    crate::limits::clear(&s.db, attempt).await;
    tracing::info!(user = %me.user, "new recovery codes");
    Ok(Ok(codes))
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
