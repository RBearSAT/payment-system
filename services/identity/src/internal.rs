//! `POST /internal/sessions/validate`: a component asks whether a browser's session is
//! good, sending the cookie's token and its own `SESSION_CHECK_TOKEN` (Bearer).
//!
//! A usable session answers 200 with who it is, when it ends unless used again, and an
//! identity token for the Broker; checking it counts as activity. Anything else is 401.
//! Nothing here is reachable from a browser: the front door only routes `/identity/…`.

use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use common::{
    identity_token::{self, CheckedSession, Identity, SessionCheck},
    server::{bearer_token, secrets_match},
};
use serde_json::json;

use crate::{AppState, sessions};

pub fn routes() -> Router<AppState> {
    Router::new().route("/internal/sessions/validate", post(validate))
}

fn refuse(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "error": why }))).into_response()
}

async fn validate(
    State(s): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<SessionCheck>, JsonRejection>,
) -> Response {
    if !secrets_match(bearer_token(&headers).as_bytes(), s.check_token.as_bytes()) {
        tracing::warn!("session check without a valid SESSION_CHECK_TOKEN");
        return refuse(StatusCode::UNAUTHORIZED, "unknown caller");
    }
    let Ok(Json(check)) = payload else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "the body must be {\"session\": \"…\"}",
        );
    };
    let session = match sessions::find(&s.db, &check.session).await {
        Ok(Some(session)) => session,
        Ok(None) => return refuse(StatusCode::UNAUTHORIZED, "no usable session"),
        Err(e) => {
            tracing::error!("session check failed: {e}");
            return refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "can't check sessions just now",
            );
        }
    };
    let who = Identity {
        user: session.user.clone(),
        role: session.role,
    };
    match s.signer.sign(&who, identity_token::BROKER) {
        Ok(token) => Json(CheckedSession {
            user: session.user,
            role: session.role,
            expires_at: session.expires_at,
            token,
        })
        .into_response(),
        Err(e) => {
            tracing::error!("{e}");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "can't sign an identity token",
            )
        }
    }
}
