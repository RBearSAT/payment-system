use axum::{
    Json,
    extract::{
        Request,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Serialize;

/// One error type for every handler; becomes a JSON response: {"error": "..."}.
pub enum AppError {
    NotFound,
    /// No token, or one the Broker doesn't know.
    Unauthorized,
    /// A known token, but its holder may not do this; the message says what's missing.
    Forbidden(String),
    /// The request is invalid; the message is safe to show to users.
    BadRequest(String),
    /// The request is valid but conflicts with the current state (e.g. changing a
    /// completed instruction).
    Conflict(String),
    Database(sqlx::Error),
    /// Something that should never happen (e.g. an unknown value read from the database).
    Internal(String),
    /// Can't be done right now (no correspondent bank to quote from): 503.
    Busy(String),
}

impl AppError {
    /// For a JSON body that isn't what the handler takes. Not the framework's text: web
    /// apps show our messages to people, and it names Rust types and can quote the value
    /// it choked on (an account number).
    pub fn bad_body(_: JsonRejection) -> Self {
        Self::BadRequest("the request couldn't be read: check its fields and their types".into())
    }

    /// The same, for a query string.
    pub fn bad_query(_: QueryRejection) -> Self {
        Self::BadRequest("the query couldn't be read: check its parameters and their types".into())
    }
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::RowNotFound => AppError::NotFound,
            // A database CHECK caught something validation missed: still the caller's input.
            sqlx::Error::Database(ref db) if db.is_check_violation() => {
                AppError::BadRequest("the request breaks a data rule".into())
            }
            // Text Postgres can't store (a null character) that validation missed: SQLSTATE
            // 22021, character_not_in_repertoire.
            sqlx::Error::Database(ref db) if db.code().as_deref() == Some("22021") => {
                AppError::BadRequest("the request has a character that isn't allowed".into())
            }
            // The database's foreign keys caught a reference to an account that doesn't exist.
            sqlx::Error::Database(ref db) if db.is_foreign_key_violation() => {
                AppError::BadRequest("an account in the request doesn't exist".into())
            }
            other => AppError::Database(other),
        }
    }
}

/// The message, for logs.
impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppError::NotFound => f.write_str("not found"),
            AppError::Unauthorized => f.write_str("no valid token"),
            AppError::Forbidden(m)
            | AppError::BadRequest(m)
            | AppError::Conflict(m)
            | AppError::Internal(m)
            | AppError::Busy(m) => f.write_str(m),
            AppError::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

/// Every error is one of ours: what the framework refuses itself (an ID in the path that
/// isn't one, a body a handler didn't look at) is answered in our words instead. Only the
/// status and path are logged, as its text can quote what was sent.
pub async fn own_errors(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let response = next.run(request).await;
    let Some(status) = common::webapi::framework_error(&response) else {
        return response;
    };
    tracing::warn!(%path, status = status.as_u16(), "request not understood");
    let message = if status.is_server_error() {
        "internal error"
    } else {
        "the request couldn't be read: check its path and fields"
    };
    let body = ErrorBody {
        error: message.into(),
    };
    (status, Json(body)).into_response()
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            AppError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
            AppError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "a valid token is required (Authorization: Bearer …)".to_string(),
            ),
            AppError::Forbidden(msg) => (StatusCode::FORBIDDEN, msg),
            AppError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
            AppError::Conflict(msg) => (StatusCode::CONFLICT, msg),
            AppError::Busy(msg) => (StatusCode::SERVICE_UNAVAILABLE, msg),
            AppError::Database(e) => {
                // Log the real error; don't leak database details to callers.
                tracing::error!("database error: {e}");
                match e {
                    // Couldn't reach the database: temporary, worth retrying.
                    sqlx::Error::PoolTimedOut | sqlx::Error::Io(_) | sqlx::Error::Tls(_) => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "database unavailable".into(),
                    ),
                    _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into()),
                }
            }
            AppError::Internal(msg) => {
                tracing::error!("internal error: {msg}");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
            }
        };
        (status, Json(ErrorBody { error: message })).into_response()
    }
}
