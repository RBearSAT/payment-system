//! Request IDs: one name for everything a single browser request causes, so it can be
//! followed from the Bank through a component and the Broker into the audit log.
//!
//! - The Bank, the only service browsers reach, gives every request a new ID
//!   ([`make_new`]), whatever the browser sent, and sends it on in `X-Request-Id`.
//! - Every other service keeps the ID it's given when it's well-formed ([`accept`]), or
//!   makes one (a direct call, a health check).
//! - While a request is handled its ID is in every log line (the `request` span from
//!   [`crate::server::serve`]), goes with every call made to another service
//!   ([`with_request_id`]: the Broker client and the session check use it), comes back
//!   in the answer's `X-Request-Id`, and is shown on error pages as a reference.
//! - The Broker stores it with each audit log row, so a row can be matched to the logs.
//!
//! An ID is only a label for finding log lines: nothing is decided by it.

use std::sync::Arc;

use axum::{
    extract::Request,
    http::{HeaderMap, HeaderValue},
    middleware::Next,
    response::Response,
};

/// The header that carries it, both ways.
pub const HEADER: &str = "x-request-id";

/// Longest ID accepted from a caller.
pub const MAX_LEN: usize = 64;

tokio::task_local! {
    /// The ID of the request being handled.
    static CURRENT: Arc<str>;
}

/// Whether `id` is fit to keep: 8 to 64 letters, digits, `.`, `_` or `-`. Nothing else,
/// so it can't break a log line or an HTML page.
pub fn valid(id: &str) -> bool {
    (8..=MAX_LEN).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A new ID: `R-` and 16 random hex digits.
pub fn generate() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("the operating system's random numbers");
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("R-{hex}")
}

/// The ID in `headers`, if there's one and it's well-formed.
pub fn from_headers(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|id| valid(id))
}

/// The ID of the request being handled, if any (none in background work).
pub fn current() -> Option<Arc<str>> {
    CURRENT.try_with(Arc::clone).ok()
}

/// Run `f` with `id` as the current request's ID: for work started without a request
/// (a background round) whose calls should be found together.
pub async fn scope<F: Future>(id: Arc<str>, f: F) -> F::Output {
    CURRENT.scope(id, f).await
}

/// Add the current request's ID (if any) to a call to another service.
pub fn with_request_id(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match current() {
        Some(id) => request.header(HEADER, &*id),
        None => request,
    }
}

/// Middleware for every service but the Bank: keep the caller's ID, or make one.
pub async fn accept(request: Request, next: Next) -> Response {
    let id = from_headers(request.headers()).map(str::to_owned);
    handle(id.unwrap_or_else(generate), request, next).await
}

/// Middleware for the Bank: always a new ID, so a browser can't choose it.
pub async fn make_new(request: Request, next: Next) -> Response {
    handle(generate(), request, next).await
}

async fn handle(id: String, mut request: Request, next: Next) -> Response {
    let value = HeaderValue::from_str(&id).expect("a valid ID is a valid header value");
    // In the request too: the log span reads it there, and the Bank passes it on.
    request.headers_mut().insert(HEADER, value.clone());
    let mut response = CURRENT.scope(Arc::from(id), next.run(request)).await;
    // A component's answer, passed on by the Bank, carries the same ID already.
    response.headers_mut().insert(HEADER, value);
    response
}

#[cfg(test)]
mod tests {
    use axum::{Router, body::Body, http::StatusCode, middleware, routing::get};
    use tower::ServiceExt;

    use super::*;

    #[test]
    fn what_is_valid() {
        assert!(valid("R-0123456789abcdef"));
        assert!(valid("abc.DEF_12-3"));
        assert!(!valid("short"), "at least 8");
        assert!(!valid(&"a".repeat(65)), "at most 64");
        assert!(valid(&"a".repeat(64)));
        for bad in [
            "has space1",
            "new\nline12",
            "<script>x",
            "quote\"123",
            "ünïcode12",
        ] {
            assert!(!valid(bad), "{bad:?}");
        }
    }

    #[test]
    fn generated_ids_are_valid_and_differ() {
        let (a, b) = (generate(), generate());
        assert!(valid(&a), "{a}");
        assert_eq!(a.len(), 18);
        assert!(a.starts_with("R-"));
        assert_ne!(a, b);
    }

    /// A service that answers with the ID it sees while handling the request.
    fn app(make: bool) -> Router {
        let router = Router::new().route(
            "/",
            get(|| async { current().map(|id| id.to_string()).unwrap_or_default() }),
        );
        if make {
            router.layer(middleware::from_fn(make_new))
        } else {
            router.layer(middleware::from_fn(accept))
        }
    }

    async fn ask(make: bool, sent: Option<&str>) -> (String, String) {
        let mut request = axum::http::Request::get("/");
        if let Some(id) = sent {
            request = request.header(HEADER, id);
        }
        let response = app(make)
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let header = response.headers()[HEADER].to_str().unwrap().to_string();
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        (header, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn accept_keeps_a_good_id_and_replaces_a_bad_one() {
        let (header, seen) = ask(false, Some("R-from-the-bank1")).await;
        assert_eq!(header, "R-from-the-bank1");
        assert_eq!(seen, "R-from-the-bank1");

        let (header, seen) = ask(false, Some("bad id")).await;
        assert!(valid(&header) && header.starts_with("R-"), "{header}");
        assert_eq!(seen, header);

        let (header, seen) = ask(false, None).await;
        assert!(header.starts_with("R-"));
        assert_eq!(seen, header);
    }

    #[tokio::test]
    async fn make_new_never_keeps_the_callers() {
        let (header, seen) = ask(true, Some("R-chosen-by-me1")).await;
        assert_ne!(header, "R-chosen-by-me1");
        assert!(header.starts_with("R-"));
        assert_eq!(seen, header);
    }

    #[tokio::test]
    async fn calls_carry_the_current_id() {
        crate::server::install_crypto();
        let client = reqwest::Client::new();
        let plain = with_request_id(client.get("http://example.invalid/"))
            .build()
            .unwrap();
        assert!(plain.headers().get(HEADER).is_none());
        let inside = scope(Arc::from("R-abcdef0123456789"), async {
            with_request_id(client.get("http://example.invalid/"))
                .build()
                .unwrap()
        })
        .await;
        assert_eq!(inside.headers()[HEADER], "R-abcdef0123456789");
    }
}
