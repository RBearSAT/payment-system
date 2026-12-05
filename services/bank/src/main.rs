//! The Bank: the system's one public address (bank.localhost) and its front door.
//!
//! It holds no business logic. Every request goes to the function that owns the longest
//! matching path prefix, from the function list (`FUNCTIONS_FILE`, see `functions.rs`),
//! in one hop: `/money/payments/...` straight to Payments, not through Money. Each
//! component checks the session itself. The Bank's own pages are the home page (`/`),
//! with a card per function, and the error pages; the home page checks the session too.
//! Pages the React frontend draws (the function list's `[web]`) are its shell, after the
//! same session check; their files (`/assets/…`) come from its nginx.
//!
//! Settings: `FUNCTIONS_FILE` (default `functions.toml`), `IDENTITY_URL` and
//! `SESSION_CHECK_TOKEN` (the home page's session check), `BROKER_CA` (the internal CA,
//! when components are reached over https), `BEHIND_PROXY` (Traefik in front: the browser's
//! address is the last `X-Forwarded-For` entry), `PUBLIC_URL` (the Bank's own address, e.g.
//! https://bank.localhost: a request for a function's old host goes there, to the
//! function's path), `PORT`, and `TLS_CERT` / `TLS_KEY`.

mod functions;
mod pages;
mod proxy;

use std::{env, path::PathBuf, sync::Arc};

use axum::{
    Router,
    extract::{Request, State},
    http::header,
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use common::{server, session::SessionChecker, webapp::client_address};

use crate::{functions::Functions, pages::PageError};

#[derive(Clone)]
pub struct AppState {
    functions: Arc<Functions>,
    sessions: Arc<SessionChecker>,
    /// For the components: never follows redirects (the browser gets them).
    http: reqwest::Client,
    behind_proxy: bool,
    /// What the browser used to reach the Bank, for `X-Forwarded-Proto`.
    https: bool,
    /// The Bank's own address, for sending old hosts here.
    public_url: Option<Arc<str>>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    server::init_tracing();
    let file =
        PathBuf::from(env::var("FUNCTIONS_FILE").unwrap_or_else(|_| "functions.toml".into()));
    let functions = Functions::load(&file)?;
    for f in functions.all() {
        tracing::info!("{} -> {} ({})", f.prefix, f.url, f.name);
    }
    if let Some(web) = functions.web() {
        tracing::info!("frontend at {}, drawing {:?}", web.url, web.pages);
    }
    let behind_proxy = env::var("BEHIND_PROXY").is_ok_and(|v| v == "true");
    let tls = env::var("TLS_CERT").is_ok();
    let http = build_client(functions.https())?;
    let state = AppState {
        functions: Arc::new(functions),
        sessions: Arc::new(SessionChecker::from_env()?),
        http,
        behind_proxy,
        https: tls || behind_proxy,
        public_url: env::var("PUBLIC_URL")
            .ok()
            .map(|u| Arc::from(u.trim_end_matches('/'))),
    };
    let router = Router::new()
        .route("/", get(pages::home))
        .route("/static/style.css", get(pages::stylesheet))
        .route("/static/mnb-logo.svg", get(pages::logo))
        .route("/static/mnb-logo-print.svg", get(pages::logo_print))
        .route("/health", get(|| async { "ok" }))
        // The frontend's view of the Bank: who is signed in, and their functions.
        .route("/api/shell", get(pages::shell))
        .route("/api/home", get(pages::home_json))
        .fallback(route)
        .layer(middleware::from_fn_with_state(state.clone(), old_hosts))
        .with_state(state);
    server::serve_edge(
        server::security_headers(router),
        server::port_from_env(3000),
    )
    .await
}

/// The client for the components. Over https it trusts only the internal CA in
/// `BROKER_CA` and checks each component's name, like every internal call; and it never
/// follows redirects.
fn build_client(https: bool) -> anyhow::Result<reqwest::Client> {
    common::server::install_crypto();
    let mut builder = reqwest::Client::builder()
        .timeout(proxy::TIMEOUT)
        .redirect(reqwest::redirect::Policy::none());
    if https {
        let path = env::var("BROKER_CA").map_err(|_| {
            anyhow::anyhow!("the functions are https, so BROKER_CA must name the internal CA certificate (ca.crt)")
        })?;
        let pem = std::fs::read(&path)
            .map_err(|e| anyhow::anyhow!("can't read BROKER_CA {path}: {e}"))?;
        builder = builder
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(&pem)?)
            .https_only(true);
    }
    Ok(builder.build()?)
}

/// A request for a host a function had before the Bank (payments.localhost, say): to its
/// path on the Bank. Only the function's home page: its old paths were different.
async fn old_hosts(State(s): State<AppState>, request: Request, next: Next) -> Response {
    // HTTP/1.1 names the host in the Host header; HTTP/2 (what Traefik speaks to us over
    // TLS) in the request's authority, with no Host header at all.
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| request.uri().host())
        .unwrap_or_default()
        .to_string();
    if let (Some(public), Some(f)) = (&s.public_url, s.functions.moved_from(&host)) {
        return Redirect::permanent(&format!("{public}{}", f.prefix)).into_response();
    }
    next.run(request).await
}

/// Everything but the Bank's own pages: to the function that owns the path.
async fn route(State(s): State<AppState>, request: Request) -> Response {
    let path = request.uri().path();
    if !functions::plain_path(path) {
        tracing::warn!(path, "refused: not a plain path");
        return PageError::BadPath.into_response();
    }
    // An app that was replaced (Payments, Transfers): a GET for its old path goes to the
    // one that took over, at its home page.
    if let Some(f) = s.functions.renamed_from(path)
        && matches!(
            *request.method(),
            axum::http::Method::GET | axum::http::Method::HEAD
        )
    {
        return Redirect::permanent(&f.prefix).into_response();
    }
    let read = matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    );
    if let Some(web) = s.functions.web()
        && read
    {
        if s.functions.drawn_by_web(path) {
            return pages::web_shell(&s, &web.url, request).await;
        }
        // Only Compose: in Kubernetes Traefik sends these to nginx itself.
        if path.starts_with(functions::ASSETS) {
            let client = client_address(&request, s.behind_proxy);
            // Plain files: nginx has no use for the session.
            let mut request = request;
            request.headers_mut().remove(header::COOKIE);
            return proxy::pass(
                &s.http,
                pages::WEB_NAME,
                &web.url,
                request,
                client,
                s.https,
                false,
            )
            .await;
        }
    }
    let Some(owner) = s.functions.owner(path) else {
        return PageError::NotFound.into_response();
    };
    let client = client_address(&request, s.behind_proxy);
    let cookies = owner.sets_cookies;
    proxy::pass(
        &s.http,
        &owner.name,
        &owner.url,
        request,
        client,
        s.https,
        cookies,
    )
    .await
}
