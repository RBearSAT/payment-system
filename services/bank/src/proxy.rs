//! Passing a request to the component that owns its path, and its answer back.
//!
//! The path and query go on unchanged, and so does `Host`, so a component's links and its
//! same-origin check see the Bank's own address. (HTTP/2, which Traefik speaks to the
//! Bank, has no `Host`: it's set from the request's authority.) On the way in the Bank:
//! - drops the hop-by-hop headers (`Connection` and those it names, `Keep-Alive`, `TE`, …);
//! - drops `X-Forwarded-*`, `Forwarded` and `X-Real-IP` from the browser, which could say
//!   anything, and sets `X-Forwarded-For` to the one address it worked out itself (so a
//!   component with `BEHIND_PROXY=true` reads the right one), plus `X-Forwarded-Proto`
//!   and `X-Forwarded-Host`;
//! - drops `Authorization`, `X-Acting-User` and `X-Identity-Token`: who is signed in is
//!   the session cookie's to say, and Identity's;
//! - refuses a body over [`MAX_BODY`].
//!
//! Redirects aren't followed: the browser gets them. A component that doesn't answer is
//! a 502 page, after [`TIMEOUT`] at most.

use std::{net::IpAddr, time::Duration};

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, Uri, header},
    response::{IntoResponse, Response},
};

use crate::pages::PageError;

/// Largest request body passed on (forms here are a few kilobytes).
pub const MAX_BODY: usize = 1024 * 1024;
/// Longest a component may take to start answering.
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// Headers that belong to one connection, not the request.
const HOP_BY_HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Headers from the browser that the Bank never passes on.
const NOT_FROM_BROWSERS: [&str; 9] = [
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "x-forwarded-port",
    "forwarded",
    "x-real-ip",
    "authorization",
    "x-acting-user",
    "x-identity-token",
];

/// Remove hop-by-hop headers, including any `Connection` names.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|n| HeaderName::from_bytes(n.trim().as_bytes()).ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(name);
    }
}

/// The host the browser asked for: the `Host` header or, as HTTP/2 has none, the
/// request's authority (without any user name, which is never part of a `Host`).
fn asked_host(headers: &HeaderMap, uri: &Uri) -> Option<HeaderValue> {
    headers.get(header::HOST).cloned().or_else(|| {
        let authority = uri.authority()?.as_str();
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        HeaderValue::from_str(host).ok()
    })
}

/// The headers to send on to a component, for a request to `uri`.
pub fn forward_headers(
    incoming: &HeaderMap,
    uri: &Uri,
    client: Option<IpAddr>,
    https: bool,
) -> HeaderMap {
    let mut h = incoming.clone();
    strip_hop_by_hop(&mut h);
    for name in NOT_FROM_BROWSERS {
        h.remove(name);
    }
    if let Some(ip) = client
        && let Ok(v) = HeaderValue::from_str(&ip.to_string())
    {
        h.insert("x-forwarded-for", v);
    }
    h.insert(
        "x-forwarded-proto",
        HeaderValue::from_static(if https { "https" } else { "http" }),
    );
    // Without it the client would name the component itself (`identity:3000`), and a write
    // that says where it's from only with `Origin` would look like another site's.
    if let Some(host) = asked_host(incoming, uri) {
        h.insert("x-forwarded-host", host.clone());
        h.insert(header::HOST, host);
    }
    h
}

/// The headers of a component's answer, for the browser. `Set-Cookie` stays only if
/// the component may set cookies (Identity, which owns the session): from any other,
/// a cookie could overwrite the session or plant one of the component's choosing.
pub fn answer_headers(answer: &HeaderMap, sets_cookies: bool) -> HeaderMap {
    let mut h = answer.clone();
    strip_hop_by_hop(&mut h);
    // The length may change if reqwest decoded anything; let hyper work it out.
    h.remove(header::CONTENT_LENGTH);
    if !sets_cookies {
        // Removes every Set-Cookie, not just the first.
        h.remove(header::SET_COOKIE);
    }
    h
}

/// Send `request` to `name` at `base_url` (a function, or the frontend's nginx) and
/// stream its answer back. `sets_cookies`: see [`answer_headers`].
pub async fn pass(
    http: &reqwest::Client,
    name: &str,
    base_url: &str,
    request: Request,
    client: Option<IpAddr>,
    https: bool,
    sets_cookies: bool,
) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    let url = format!("{base_url}{path}");
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return PageError::TooLarge.into_response();
    };
    let headers = forward_headers(&parts.headers, &parts.uri, client, https);
    let sent = http
        .request(parts.method.clone(), &url)
        .headers(headers)
        .body(body)
        .send()
        .await;
    let answer = match sent {
        Ok(answer) => answer,
        Err(e) => {
            tracing::warn!(function = %name, "{} {path}: no answer: {e}", parts.method);
            return PageError::NotResponding(name.to_string()).into_response();
        }
    };
    if !sets_cookies && answer.headers().contains_key(header::SET_COOKIE) {
        tracing::warn!(function = %name, "{} {path}: dropped its Set-Cookie", parts.method);
    }
    let mut response = Response::builder().status(answer.status());
    if let Some(h) = response.headers_mut() {
        *h = answer_headers(answer.headers(), sets_cookies);
    }
    response
        .body(Body::from_stream(answer.bytes_stream()))
        .unwrap_or_else(|_| PageError::NotResponding(name.to_string()).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwards_only_what_it_should() {
        let mut h = HeaderMap::new();
        for (k, v) in [
            ("host", "bank.localhost"),
            ("cookie", "__Host-session=abc"),
            ("x-forwarded-for", "6.6.6.6"),
            ("forwarded", "for=6.6.6.6"),
            ("authorization", "Basic xyz"),
            ("x-acting-user", "alice"),
            ("x-identity-token", "v4.public.forged"),
            ("connection", "keep-alive, x-secret"),
            ("x-secret", "1"),
            ("te", "trailers"),
            ("sec-fetch-site", "same-origin"),
        ] {
            h.append(k, HeaderValue::from_static(v));
        }
        let uri = Uri::from_static("/identity/sign-in");
        let out = forward_headers(&h, &uri, Some("203.0.113.9".parse().unwrap()), true);
        assert_eq!(out["host"], "bank.localhost");
        assert_eq!(out["cookie"], "__Host-session=abc");
        assert_eq!(out["sec-fetch-site"], "same-origin");
        assert_eq!(out["x-forwarded-for"], "203.0.113.9");
        assert_eq!(out.get_all("x-forwarded-for").iter().count(), 1);
        assert_eq!(out["x-forwarded-proto"], "https");
        assert_eq!(out["x-forwarded-host"], "bank.localhost");
        for gone in [
            "forwarded",
            "authorization",
            "x-acting-user",
            "x-identity-token",
            "connection",
            "x-secret",
            "te",
        ] {
            assert!(!out.contains_key(gone), "{gone}");
        }
    }

    #[test]
    fn http2_requests_keep_their_host() {
        // HTTP/2: no Host header; the URI has the authority.
        let uri = Uri::from_static("https://bank.home.arpa/identity/sign-in");
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-host", HeaderValue::from_static("evil.example"));
        let out = forward_headers(&h, &uri, None, true);
        assert_eq!(out["host"], "bank.home.arpa");
        assert_eq!(out["x-forwarded-host"], "bank.home.arpa");
        // So a component sees our own Origin as ours, and another site's as not.
        let refused = |origin: &'static str| {
            let mut out = out.clone();
            out.insert("origin", HeaderValue::from_static(origin));
            common::webapp::is_cross_origin(&out)
        };
        assert!(!refused("https://bank.home.arpa"));
        assert!(refused("https://evil.example"));
        assert!(refused("https://identity:3000"));

        let named = Uri::from_static("https://bank.home.arpa@evil.example:8443/");
        let out = forward_headers(&HeaderMap::new(), &named, None, true);
        assert_eq!(out["host"], "evil.example:8443", "never the user name");
        // Nothing says: nothing is made up.
        let out = forward_headers(&HeaderMap::new(), &Uri::from_static("/x"), None, true);
        assert!(!out.contains_key("host"));
    }

    #[test]
    fn only_identity_sets_cookies() {
        let mut h = HeaderMap::new();
        for (k, v) in [
            ("content-type", "text/html"),
            ("content-length", "12"),
            ("set-cookie", "__Host-session=planted; Path=/; Secure"),
            ("set-cookie", "other=1"),
            ("connection", "close"),
        ] {
            h.append(k, HeaderValue::from_static(v));
        }
        let other = answer_headers(&h, false);
        assert!(!other.contains_key("set-cookie"));
        assert_eq!(other["content-type"], "text/html");
        assert!(!other.contains_key("content-length"));
        assert!(!other.contains_key("connection"));

        let identity = answer_headers(&h, true);
        assert_eq!(identity.get_all("set-cookie").iter().count(), 2);
    }
}
