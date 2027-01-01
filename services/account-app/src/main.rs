//! Accounts web app. It talks only to the Payment Broker, never to the database.
//! Its pages are in `pages.rs` and `templates/`; the header, connectivity and error
//! pages come from the shared shell in `common::webapp`.

mod api;
mod days;
mod notices;
mod pages;
mod products;
mod statement_pdf;
mod statements;

use common::webapp::{self, AppInfo, NavLink};

static APP: AppInfo = AppInfo {
    name: "Account Management",
    slug: "accounts",
    base: "/accounts",
    description: "Open and manage accounts.",
    nav: &[
        NavLink {
            label: "Accounts",
            href: "",
            admin_only: false,
        },
        NavLink {
            label: "Products",
            href: "/products",
            admin_only: false,
        },
        NavLink {
            label: "Days",
            href: "/days",
            admin_only: true,
        },
    ],
    broker_token: "ACCOUNT_TOKEN",
    admins_only: false,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run_with_api(
        &APP,
        pages::routes(),
        pages::api_routes()
            .merge(api::routes())
            .merge(products::routes())
            .merge(days::routes())
            .merge(statements::routes())
            .merge(notices::routes()),
    )
    .await
}
