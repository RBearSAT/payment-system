//! Plumbing every service needs, so each `main` only has to describe its routes.

use std::{env, net::SocketAddr, time::Duration};

use axum::{
    Router,
    http::{
        HeaderName, HeaderValue, StatusCode,
        header::{
            CONTENT_SECURITY_POLICY, REFERRER_POLICY, STRICT_TRANSPORT_SECURITY,
            X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
        },
    },
};
use hyper_util::rt::TokioExecutor;
use tower_http::{set_header::SetResponseHeaderLayer, timeout::TimeoutLayer, trace::TraceLayer};
use tracing_subscriber::EnvFilter;

use crate::request_id;

/// The system's version (all crates share the workspace version).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Log to stdout. Control verbosity with RUST_LOG, e.g. RUST_LOG=debug,hyper=info.
/// Safe to call again: an app that logs before `webapp::run` sets it up first.
pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .try_init();
}

/// The machine this process runs on. In Kubernetes HOSTNAME is the pod name,
/// in Docker it's the container id, and on Windows (`cargo run`) it's COMPUTERNAME.
pub fn hostname() -> String {
    env::var("HOSTNAME")
        .or_else(|_| env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "unknown".into())
}

/// The port to listen on: $PORT, or `default` if it's unset or invalid.
pub fn port_from_env(default: u16) -> u16 {
    env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(default)
}

/// Browser-facing security headers for the web apps. The CSP only allows scripts, styles
/// and images from the app itself, so keep CSS in a file rather than inline.
pub fn security_headers<S: Clone + Send + Sync + 'static>(router: Router<S>) -> Router<S> {
    router
        .layer(header(X_CONTENT_TYPE_OPTIONS, "nosniff"))
        // Once a browser has seen an app over HTTPS, it uses only HTTPS for that host for a
        // year (and for any host under it), without first trying plain HTTP. Browsers
        // ignore this header on plain HTTP (Compose), so it's safe to always send.
        .layer(header(
            STRICT_TRANSPORT_SECURITY,
            "max-age=31536000; includeSubDomains",
        ))
        .layer(header(X_FRAME_OPTIONS, "DENY"))
        .layer(header(REFERRER_POLICY, "same-origin"))
        .layer(header(
            CONTENT_SECURITY_POLICY,
            "default-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ))
}

fn header(name: HeaderName, value: &'static str) -> SetResponseHeaderLayer<HeaderValue> {
    SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
}

/// Whether a secret someone sent (a token, a password) is the expected one. Both are
/// hashed first and the hashes compared in full, so the time taken doesn't reveal where
/// they differ or how long the expected one is. An empty expected secret never matches.
pub fn secrets_match(given: &[u8], expected: &[u8]) -> bool {
    use sha2::{Digest, Sha256};
    if expected.is_empty() {
        return false;
    }
    let (a, b) = (Sha256::digest(given), Sha256::digest(expected));
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// The token in `Authorization: Bearer <token>`, or "" if there isn't one.
pub fn bearer_token(headers: &axum::http::HeaderMap) -> &str {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("")
}

/// Choose rustls' crypto (aws-lc-rs) for the whole process. Safe to call more than once.
///
/// With the `prefer-post-quantum` feature, every TLS connection (as client or server)
/// offers the hybrid post-quantum key exchange X25519MLKEM768 first, so a recorded
/// session can't be decrypted later by a quantum computer. A peer without it falls back
/// to X25519. Certificates are unchanged (ECDSA): this protects the session keys, not
/// the signatures.
pub fn install_crypto() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// Serve `router` on 0.0.0.0:`port` (all interfaces, so it's reachable from outside the
/// container) until Ctrl+C or SIGTERM, letting in-flight requests finish.
///
/// With `TLS_CERT` and `TLS_KEY` (PEM file paths, from `settlement-app certgen`) it
/// serves HTTPS only; the Broker always runs this way outside `cargo run`.
///
/// Each request keeps the request ID its caller sent ([`request_id::accept`]): for every
/// service but the Bank, which uses [`serve_edge`].
pub async fn serve(router: Router, port: u16) -> anyhow::Result<()> {
    serve_with(router, port, false).await
}

/// [`serve`] for the Bank, the one service browsers reach: every request gets a new
/// request ID, whatever the browser sent ([`request_id::make_new`]).
pub async fn serve_edge(router: Router, port: u16) -> anyhow::Result<()> {
    serve_with(router, port, true).await
}

/// Every log line written while a request is handled names its request ID. The
/// request ID middleware (outside the trace layer) has put a valid one in the headers.
fn request_span(request: &axum::http::Request<axum::body::Body>) -> tracing::Span {
    let id = request_id::from_headers(request.headers()).unwrap_or("-");
    tracing::info_span!("request", request_id = %id)
}

async fn serve_with(router: Router, port: u16, edge: bool) -> anyhow::Result<()> {
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let router = router
        // A request (headers and body) that isn't answered in time gets 408, so a slow or
        // stalled client can't hold a handler open.
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            REQUEST_TIMEOUT,
        ))
        .layer(TraceLayer::new_for_http().make_span_with(request_span));
    // Outermost, so the ID is settled before anything else sees the request.
    let router = if edge {
        router.layer(axum::middleware::from_fn(request_id::make_new))
    } else {
        router.layer(axum::middleware::from_fn(request_id::accept))
    };
    let app = router
        // So handlers can see who connected (the sign-in limits are per address).
        .into_make_service_with_connect_info::<SocketAddr>();
    let handle = axum_server::Handle::<SocketAddr>::new();
    tokio::spawn({
        let handle = handle.clone();
        async move {
            shutdown_signal().await;
            handle.graceful_shutdown(Some(Duration::from_secs(10)));
        }
    });
    match (env::var("TLS_CERT"), env::var("TLS_KEY")) {
        (Ok(cert), Ok(key)) => {
            install_crypto();
            let config = axum_server::tls_rustls::RustlsConfig::from_pem_file(&cert, &key)
                .await
                .map_err(|e| anyhow::anyhow!("can't load TLS_CERT {cert} / TLS_KEY {key}: {e}"))?;
            // The TLS handshake has its own 10-second limit (axum-server's default).
            let mut server = axum_server::bind_rustls(addr, config).handle(handle);
            limit_slow_clients(server.http_builder());
            tracing::info!("listening on https://{addr}");
            server.serve(app).await?;
        }
        (Err(_), Err(_)) => {
            let mut server = axum_server::bind(addr).handle(handle);
            limit_slow_clients(server.http_builder());
            tracing::info!("listening on http://{addr}");
            server.serve(app).await?;
        }
        _ => anyhow::bail!("set both TLS_CERT and TLS_KEY, or neither"),
    }
    Ok(())
}

/// How long a client has to send its request headers. Without a limit, a client that
/// trickles them in (a "slowloris") holds a connection open for as long as it likes.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a whole request may take, body and handler included.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

fn limit_slow_clients(builder: &mut hyper_util::server::conn::auto::Builder<TokioExecutor>) {
    // axum-server installs the timer this needs, but turns the limit off by default.
    builder.http1().header_read_timeout(Some(HEADER_TIMEOUT));
}

/// Ctrl+C locally, SIGTERM from `docker stop` or Kubernetes.
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.ok();
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            // Keep serving rather than crash; Ctrl+C (and SIGKILL) still stop it.
            Err(e) => {
                tracing::warn!("can't listen for SIGTERM ({e}): stop with Ctrl+C");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};

    use super::*;

    #[test]
    fn tls_offers_post_quantum_key_exchange_first() {
        install_crypto();
        let provider = rustls::crypto::CryptoProvider::get_default().expect("installed");
        let groups: Vec<_> = provider.kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(
            groups.first(),
            Some(&rustls::NamedGroup::X25519MLKEM768),
            "{groups:?}"
        );
        assert!(
            groups.contains(&rustls::NamedGroup::X25519),
            "classical fallback: {groups:?}"
        );
    }

    #[test]
    fn secrets_match_only_when_equal() {
        assert!(secrets_match(b"secret", b"secret"));
        assert!(!secrets_match(b"secreT", b"secret"));
        assert!(!secrets_match(b"secre", b"secret"));
        assert!(!secrets_match(b"", b""), "an empty secret never matches");
    }

    #[test]
    fn reads_bearer_tokens() {
        let with = |v: &'static str| {
            let mut h = HeaderMap::new();
            h.insert(AUTHORIZATION, HeaderValue::from_static(v));
            h
        };
        assert_eq!(bearer_token(&with("Bearer abc ")), "abc");
        assert_eq!(bearer_token(&with("Bearerabc")), "", "needs the space");
        assert_eq!(bearer_token(&with("abc")), "");
        assert_eq!(bearer_token(&HeaderMap::new()), "");
    }
}
