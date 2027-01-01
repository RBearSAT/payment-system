//! The Bank's own answers: the home page's data (one card per function, with its health
//! and headline numbers) and `/api/shell` for the React frontend, the frontend's page
//! shell for every page it draws (after the session check), the stylesheet the
//! server-drawn pages share with it, and the error pages.

use std::time::{Duration, Instant};

use axum::{
    extract::{Request, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use common::{
    session::{self, Checked},
    users::Role,
    webapi::{ApiError, HeaderLink, Home, HomeCard, Shell, ShellFunction},
    webapp::{HomeSummary, PageError as ComponentError},
};

use crate::{AppState, functions::Function};

// ---- Errors ----

#[derive(Debug)]
pub enum PageError {
    NotFound,
    /// A path with `..`, `//` and the like.
    BadPath,
    TooLarge,
    /// A component didn't answer (its name).
    NotResponding(String),
    /// Identity couldn't be asked about the session.
    IdentityUnavailable,
}

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        let not_responding;
        let (status, title, message) = match &self {
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "Not found",
                "There's no such page at the Bank.",
            ),
            Self::BadPath => (
                StatusCode::BAD_REQUEST,
                "Not a page",
                "That address isn't one the Bank uses.",
            ),
            Self::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "Too large",
                "That was more than a form should send.",
            ),
            Self::NotResponding(name) => {
                not_responding = format!("{name} isn't responding just now. Try again shortly.");
                (
                    StatusCode::BAD_GATEWAY,
                    "Not responding",
                    not_responding.as_str(),
                )
            }
            Self::IdentityUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Can't check your sign-in",
                "Identity isn't responding, so the Bank can't tell whether you're signed in. Try again shortly.",
            ),
        };
        let body = common::html::error_page(
            status.as_u16(),
            title,
            message,
            "money",
            None,
            ("/", "the Bank"),
        );
        (status, Html(body)).into_response()
    }
}

pub async fn stylesheet() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        // The frontend's own, also used by sign-in and the error pages.
        include_str!("../../../frontend/src/style.css"),
    )
}

/// Mock National Bank's logo: `/static/mnb-logo.svg` (cream and gold on navy, for the
/// pages and the tab's icon) and `/static/mnb-logo-print.svg` (navy and gold on paper,
/// for print). Served without a session, like the stylesheet: sign-in shows it.
pub async fn logo() -> impl IntoResponse {
    svg(include_str!("../../../frontend/src/assets/mnb-logo.svg"))
}

pub async fn logo_print() -> impl IntoResponse {
    svg(include_str!(
        "../../../frontend/src/assets/mnb-logo-print.svg"
    ))
}

fn svg(body: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
}

// ---- Home ----

/// Who is signed in, or the answer that sends the browser to sign in (and back to
/// `back_to`), or says Identity can't be asked. These are pages, so a remembered answer
/// is enough. A change is checked again by the component that carries it out.
async fn signed_in(
    s: &AppState,
    headers: &axum::http::HeaderMap,
    back_to: &str,
) -> Result<common::identity_token::CheckedSession, Box<Response>> {
    let checked = match session::cookie_token(headers) {
        Some(token) => s.sessions.check(&token).await,
        None => Checked::SignIn,
    };
    match checked {
        Checked::Valid(who) => Ok(who),
        Checked::SignIn => Err(Box::new(session::sign_in_redirect(back_to, false))),
        Checked::Unavailable(e) => {
            tracing::error!("can't check the session: {e}");
            Err(Box::new(PageError::IdentityUnavailable.into_response()))
        }
    }
}

/// `GET /`: the frontend's home page, after the session check.
pub async fn home(State(s): State<AppState>, request: Request) -> Response {
    match s.functions.web() {
        Some(web) => {
            let url = web.url.clone();
            web_shell(&s, &url, request).await
        }
        None => PageError::NotFound.into_response(),
    }
}

/// The home page's cards for whoever's signed in, each checked at once.
async fn load_home(
    s: &AppState,
    who: common::identity_token::CheckedSession,
    headers: &axum::http::HeaderMap,
) -> Home {
    let cookie = headers.get(header::COOKIE).cloned();
    let cards = s.functions.cards(who.role);
    Home {
        cards: futures_join(cards.iter().map(|f| card(s, f, cookie.clone()))).await,
        is_admin: who.role == Role::Admin,
        user: who.user,
    }
}

// ---- The React frontend ----

/// Who is signed in, for the JSON API: a 401 (`sign_in`), not a redirect, without one.
/// These routes are reads. A change is checked again by the component that carries it out.
async fn api_session(
    s: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<common::identity_token::CheckedSession, Box<Response>> {
    let checked = match session::cookie_token(headers) {
        Some(token) => s.sessions.check(&token).await,
        None => Checked::SignIn,
    };
    match checked {
        Checked::Valid(who) => Ok(who),
        Checked::SignIn => Err(Box::new(no_store(ApiError::SignIn.into_response()))),
        Checked::Unavailable(e) => {
            tracing::error!("can't check the session: {e}");
            Err(Box::new(no_store(
                ApiError::Page(ComponentError::IdentityUnavailable).into_response(),
            )))
        }
    }
}

/// `GET /api/home`: the home page's cards, as JSON.
pub async fn home_json(State(s): State<AppState>, request: Request) -> Response {
    let who = match api_session(&s, request.headers()).await {
        Ok(who) => who,
        Err(answer) => return *answer,
    };
    no_store(axum::Json(load_home(&s, who, request.headers()).await).into_response())
}

/// `GET /api/shell`: who is signed in, and the functions they may use (the home page's
/// cards), as JSON. Without a session it's a 401 (`sign_in`), not a redirect.
pub async fn shell(State(s): State<AppState>, request: Request) -> Response {
    let who = match api_session(&s, request.headers()).await {
        Ok(who) => who,
        Err(answer) => return *answer,
    };
    let functions = s
        .functions
        .cards(who.role)
        .into_iter()
        .map(|f| ShellFunction {
            name: f.name.clone(),
            slug: f.slug.clone(),
            href: f.prefix.clone(),
            description: f.description.clone(),
            links: f
                .links
                .iter()
                .map(|l| HeaderLink {
                    label: l.label.clone(),
                    href: l.href.clone(),
                })
                .collect(),
        })
        .collect();
    no_store(
        axum::Json(Shell {
            is_admin: who.role == Role::Admin,
            user: who.user,
            functions,
        })
        .into_response(),
    )
}

/// Someone's data: no browser keeps it.
fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

/// What the frontend is called in logs and the "not responding" page.
pub const WEB_NAME: &str = "The web frontend";

/// A page the frontend draws: its shell (`index.html` from nginx), once the session is
/// checked, so signing in works as on every other page. The shell holds no data of its
/// own; the page asks its component's API for that.
pub async fn web_shell(s: &AppState, web_url: &str, request: Request) -> Response {
    let back_to = request
        .uri()
        .path_and_query()
        .map_or("/", |p| p.as_str())
        .to_string();
    if let Err(answer) = signed_in(s, request.headers(), &back_to).await {
        return *answer;
    }
    let fetched = s
        .http
        .get(format!("{web_url}/index.html"))
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    let html = match fetched {
        Ok(r) if r.status().is_success() => r.text().await.map_err(|e| e.to_string()),
        Ok(r) => Err(format!("answered {}", r.status())),
        Err(e) => Err(e.to_string()),
    };
    match html {
        Ok(html) => ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response(),
        Err(e) => {
            tracing::warn!("{WEB_NAME}: no shell: {e}");
            PageError::NotResponding(WEB_NAME.into()).into_response()
        }
    }
}

/// Run every card's checks at once, keeping the cards in order.
async fn futures_join<F>(cards: impl Iterator<Item = F>) -> Vec<HomeCard>
where
    F: Future<Output = HomeCard> + Send + 'static,
{
    let mut out = Vec::new();
    let mut set = tokio::task::JoinSet::new();
    for (i, f) in cards.enumerate() {
        set.spawn(async move { (i, f.await) });
    }
    while let Some(Ok(done)) = set.join_next().await {
        out.push(done);
    }
    out.sort_by_key(|(i, _)| *i);
    out.into_iter().map(|(_, c)| c).collect()
}

fn card(
    s: &AppState,
    f: &Function,
    cookie: Option<axum::http::HeaderValue>,
) -> impl Future<Output = HomeCard> + Send + 'static {
    let http = s.http.clone();
    let f = f.clone();
    async move {
        let started = Instant::now();
        let health_url = format!("{}{}", f.url, f.health);
        let up = match http
            .get(&health_url)
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => Some(started.elapsed()),
            Ok(r) => {
                tracing::warn!(function = %f.name, "health answered {}", r.status());
                None
            }
            Err(e) => {
                tracing::warn!(function = %f.name, "health didn't answer: {e}");
                None
            }
        };
        // The card's numbers come from the component itself, as the person signed in:
        // their cookie goes along, so it checks the session like any other request.
        let mut lines = Vec::new();
        if let (Some(_), Some(path)) = (up, &f.summary) {
            let mut req = http
                .get(format!("{}{path}", f.url))
                .timeout(Duration::from_secs(3));
            if let Some(c) = cookie {
                req = req.header(header::COOKIE, c);
            }
            match req.send().await {
                Ok(r) if r.status().is_success() => match r.json::<HomeSummary>().await {
                    Ok(summary) => {
                        lines = summary.lines;
                    }
                    Err(e) => tracing::warn!(function = %f.name, "summary didn't make sense: {e}"),
                },
                Ok(r) => tracing::warn!(function = %f.name, "summary answered {}", r.status()),
                Err(e) => tracing::warn!(function = %f.name, "summary didn't answer: {e}"),
            }
        }
        HomeCard {
            href: f.prefix.clone(),
            up: up.is_some(),
            health: match up {
                Some(d) if d < Duration::from_millis(1) => "Up · <1 ms".into(),
                Some(d) => format!("Up · {} ms", d.as_millis()),
                None => "Not responding".into(),
            },
            lines,
            links: f
                .links
                .iter()
                .map(|l| HeaderLink {
                    label: l.label.clone(),
                    href: l.href.clone(),
                })
                .collect(),
            name: f.name,
            slug: f.slug,
            description: f.description,
        }
    }
}
