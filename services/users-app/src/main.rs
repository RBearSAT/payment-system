//! Users web app: who may sign in to the Payment System. Admins only: add people with a
//! password, make them admins or not, set a new password, and disable or re-enable them
//! (nobody is deleted, so their name in the audit log stays theirs).
//!
//! It talks only to the Broker, with its own token (`ADMIN_TOKEN`); the Broker checks
//! again that the person signed in is an active admin before every change, and logs each
//! one. Its pages are in `pages.rs` and `templates/`.

mod pages;

use common::webapp::{self, AppInfo, NavLink};

static APP: AppInfo = AppInfo {
    name: "Users",
    slug: "users",
    description: "Who may sign in, and with what role.",
    nav: &[NavLink {
        label: "Users",
        href: "/",
    }],
    broker_token: "ADMIN_TOKEN",
    admins_only: true,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, pages::routes()).await
}
