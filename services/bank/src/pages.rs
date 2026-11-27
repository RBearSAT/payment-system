//! The Bank's own pages: the home page (one card per function, with its health and
//! headline numbers) and the error pages. The home page needs a session, like every page.

use std::time::{Duration, Instant};

use askama::Template;
use axum::{
    extract::{Request, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use common::{
    session::{self, Checked},
    users::Role,
    webapp::HomeSummary,
};

use crate::{AppState, functions::Function};

// ---- Errors ----

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage<'a> {
    title: &'a str,
    message: &'a str,
}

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
        let body = ErrorPage { title, message }
            .render()
            .unwrap_or_else(|_| message.to_string());
        (status, Html(body)).into_response()
    }
}

pub async fn stylesheet() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        include_str!("../../../crates/common/static/style.css"),
    )
}

// ---- Home ----

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage {
    user: String,
    is_admin: bool,
    cards: Vec<Card>,
}

struct Card {
    name: String,
    slug: String,
    href: String,
    description: String,
    up: bool,
    health: String,
    lines: Vec<(String, String)>,
    links: Vec<(String, String)>,
}

/// `GET /`: needs a session, like every page.
pub async fn home(State(s): State<AppState>, request: Request) -> Response {
    let headers = request.headers();
    let checked = match session::cookie_token(headers) {
        Some(token) => s.sessions.check(&token).await,
        None => Checked::SignIn,
    };
    let who = match checked {
        Checked::Valid(who) => who,
        Checked::SignIn => return session::sign_in_redirect("/", false),
        Checked::Unavailable(e) => {
            tracing::error!("can't check the session: {e}");
            return PageError::IdentityUnavailable.into_response();
        }
    };
    let cookie = headers.get(header::COOKIE).cloned();
    let cards = s.functions.cards(who.role);
    let filled = futures_join(cards.iter().map(|f| card(&s, f, cookie.clone()))).await;
    let page = HomePage {
        user: who.user,
        is_admin: who.role == Role::Admin,
        cards: filled,
    };
    match page.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!("template error: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Run every card's checks at once, keeping the cards in order.
async fn futures_join<F>(cards: impl Iterator<Item = F>) -> Vec<Card>
where
    F: Future<Output = Card> + Send + 'static,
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
) -> impl Future<Output = Card> + Send + 'static {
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
                        lines = summary
                            .lines
                            .into_iter()
                            .map(|l| (l.label, l.value))
                            .collect();
                    }
                    Err(e) => tracing::warn!(function = %f.name, "summary didn't make sense: {e}"),
                },
                Ok(r) => tracing::warn!(function = %f.name, "summary answered {}", r.status()),
                Err(e) => tracing::warn!(function = %f.name, "summary didn't answer: {e}"),
            }
        }
        Card {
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
                .map(|l| (l.label.clone(), l.href.clone()))
                .collect(),
            name: f.name,
            slug: f.slug,
            description: f.description,
        }
    }
}
