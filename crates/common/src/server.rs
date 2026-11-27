//! Plumbing every service needs, so each `main` only has to describe its routes.

use std::{env, net::SocketAddr};

use axum::{
    Router,
    http::{
        HeaderName, HeaderValue,
        header::{
            CONTENT_SECURITY_POLICY, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
        },
    },
};
use tower_http::{set_header::SetResponseHeaderLayer, trace::TraceLayer};
use tracing_subscriber::EnvFilter;

/// The system's version (all crates share the workspace version).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Log to stdout. Control verbosity with RUST_LOG, e.g. RUST_LOG=debug,hyper=info
pub fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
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

/// Choose rustls' crypto (ring) for the whole process. Safe to call more than once.
pub fn install_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Serve `router` on 0.0.0.0:`port` (all interfaces, so it's reachable from outside the
/// container) until Ctrl+C or SIGTERM, letting in-flight requests finish.
///
/// With `TLS_CERT` and `TLS_KEY` (PEM file paths, from `settlement-app certgen`) it
/// serves HTTPS only; the Broker always runs this way outside `cargo run`.
pub async fn serve(router: Router, port: u16) -> anyhow::Result<()> {
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let app = router.layer(TraceLayer::new_for_http());
    match (env::var("TLS_CERT"), env::var("TLS_KEY")) {
        (Ok(cert), Ok(key)) => {
            install_crypto();
            let config = axum_server::tls_rustls::RustlsConfig::from_pem_file(&cert, &key)
                .await
                .map_err(|e| anyhow::anyhow!("can't load TLS_CERT {cert} / TLS_KEY {key}: {e}"))?;
            let handle = axum_server::Handle::<SocketAddr>::new();
            tokio::spawn({
                let handle = handle.clone();
                async move {
                    shutdown_signal().await;
                    handle.graceful_shutdown(Some(std::time::Duration::from_secs(10)));
                }
            });
            tracing::info!("listening on https://{addr}");
            axum_server::bind_rustls(addr, config)
                .handle(handle)
                .serve(app.into_make_service())
                .await?;
        }
        (Err(_), Err(_)) => {
            let listener = tokio::net::TcpListener::bind(addr).await?;
            tracing::info!("listening on http://{addr}");
            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown_signal())
                .await?;
        }
        _ => anyhow::bail!("set both TLS_CERT and TLS_KEY, or neither"),
    }
    Ok(())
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
