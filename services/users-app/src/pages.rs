//! The Users app's pages: the list of users, with forms to add someone, change their
//! role, disable or re-enable them, and set their password.
//!
//! Passwords go straight to the Broker (which hashes them) and are never logged, shown
//! again, or put back into a form.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use common::{
    broker::BrokerError,
    users::{self, MIN_PASSWORD_LEN, NewUser, PasswordReset, Role, User, UserChange},
    webapp::{AppContext, AppInfo, Notice, PageError, capitalize, render},
};
use serde::Deserialize;

pub fn routes() -> Router<AppContext> {
    Router::new()
        .route("/", get(list))
        .route("/users", post(create))
        .route("/users/{id}", post(change))
        .route("/users/{id}/password", post(set_password))
}

#[derive(Template)]
#[template(path = "users.html")]
struct UsersPage {
    app: &'static AppInfo,
    me: String,
    rows: Vec<Row>,
    notice: Option<Notice>,
    /// The add-user form, refilled after a refusal (never the password).
    new_name: String,
    new_admin: bool,
    form_error: Option<String>,
    min_len: usize,
}

struct Row {
    id: i64,
    name: String,
    role: Role,
    active: bool,
    is_me: bool,
    created: String,
    password_changed: String,
}

impl Row {
    fn new(u: User, me: &str) -> Self {
        let day = |t: chrono::DateTime<chrono::Utc>| t.format("%Y-%m-%d %H:%M").to_string();
        Self {
            is_me: u.name == me,
            id: u.id,
            role: u.role,
            active: u.active,
            created: day(u.created_at),
            password_changed: day(u.password_changed_at),
            name: u.name,
        }
    }
}

fn me() -> String {
    users::acting_user()
        .map(|u| u.to_string())
        .unwrap_or_default()
}

async fn page(
    ctx: &AppContext,
    notice: Option<Notice>,
    new_name: String,
    new_admin: bool,
    form_error: Option<String>,
) -> Result<Response, PageError> {
    let me = me();
    let list = ctx.broker.list_users().await?;
    let status = if form_error.is_some() || notice.as_ref().is_some_and(|n| n.is_error) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    let html = render(UsersPage {
        app: ctx.app,
        rows: list.into_iter().map(|u| Row::new(u, &me)).collect(),
        me,
        notice,
        new_name,
        new_admin,
        form_error,
        min_len: MIN_PASSWORD_LEN,
    })?;
    Ok((status, html).into_response())
}

async fn error_page(ctx: &AppContext, msg: String) -> Result<Response, PageError> {
    page(
        ctx,
        Some(Notice::error(capitalize(&msg))),
        String::new(),
        false,
        None,
    )
    .await
}

// ---- GET / ----

#[derive(Deserialize)]
struct ListQuery {
    added: Option<String>,
    changed: Option<String>,
    password: Option<String>,
}

async fn list(
    State(ctx): State<AppContext>,
    Query(q): Query<ListQuery>,
) -> Result<Response, PageError> {
    // A name from the URL is only shown if it's a valid name, so nothing odd is echoed.
    let named = |n: Option<String>| n.filter(|n| users::valid_name(n));
    let notice = if let Some(n) = named(q.added) {
        Some(Notice::info(format!(
            "{n} added. Give them their password: they can change it on the Password page."
        )))
    } else if let Some(n) = named(q.changed) {
        Some(Notice::info(format!("{n} updated.")))
    } else {
        named(q.password).map(|n| {
            Notice::info(format!(
                "{n}'s password is set. The old one stops working within a minute."
            ))
        })
    };
    page(&ctx, notice, String::new(), false, None).await
}

fn done(key: &str, name: &str) -> Response {
    Redirect::to(&format!("/?{key}={name}")).into_response()
}

// ---- POST /users ----

#[derive(Deserialize)]
struct AddForm {
    name: String,
    role: String,
    password: String,
    confirm_password: String,
}

async fn create(
    State(ctx): State<AppContext>,
    Form(form): Form<AddForm>,
) -> Result<Response, PageError> {
    let name = form.name.trim().to_string();
    let admin = form.role == "admin";
    let refuse = |msg: String| page(&ctx, None, name.clone(), admin, Some(capitalize(&msg)));
    if !users::valid_name(&name) {
        return refuse("a name is 1-64 letters, digits, '.', '_', '-' or '@'".into()).await;
    }
    if form.password != form.confirm_password {
        return refuse("the password and its confirmation don't match".into()).await;
    }
    if let Err(msg) = users::check_new_password(&form.name, &form.password) {
        return refuse(msg).await;
    }
    let new = NewUser {
        name: name.clone(),
        password: form.password,
        role: if admin { Role::Admin } else { Role::User },
    };
    match ctx.broker.create_user(&new).await {
        Ok(u) => Ok(done("added", &u.name)),
        Err(BrokerError::Rejected(msg)) => refuse(msg).await,
        Err(e) => Err(e.into()),
    }
}

// ---- POST /users/{id} ----

#[derive(Deserialize)]
struct ChangeForm {
    /// "admin" / "user", or "disable" / "enable".
    to: String,
}

async fn change(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<ChangeForm>,
) -> Result<Response, PageError> {
    let change = match form.to.as_str() {
        "admin" => UserChange {
            role: Some(Role::Admin),
            ..Default::default()
        },
        "user" => UserChange {
            role: Some(Role::User),
            ..Default::default()
        },
        "disable" => UserChange {
            active: Some(false),
            ..Default::default()
        },
        "enable" => UserChange {
            active: Some(true),
            ..Default::default()
        },
        _ => return Err(PageError::BadRequest("Unknown change.".into())),
    };
    match ctx.broker.change_user(id, &change).await {
        Ok(u) => Ok(done("changed", &u.name)),
        Err(BrokerError::Rejected(msg)) => error_page(&ctx, msg).await,
        Err(e) => Err(e.into()),
    }
}

// ---- POST /users/{id}/password ----

#[derive(Deserialize)]
struct PasswordForm {
    password: String,
    confirm_password: String,
}

async fn set_password(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Form(form): Form<PasswordForm>,
) -> Result<Response, PageError> {
    if form.password != form.confirm_password {
        return error_page(&ctx, "the password and its confirmation don't match".into()).await;
    }
    if let Err(msg) = users::check_new_password("", &form.password) {
        return error_page(&ctx, msg).await;
    }
    let reset = PasswordReset {
        password: form.password,
    };
    match ctx.broker.reset_password(id, &reset).await {
        Ok(u) => Ok(done("password", &u.name)),
        Err(BrokerError::Rejected(msg)) => error_page(&ctx, msg).await,
        Err(e) => Err(e.into()),
    }
}
