//! Accounts web app. It talks only to the Payment Broker, never to the database.
//! Its pages are in `pages.rs` and `templates/`; the header, connectivity and error
//! pages come from the shared shell in `common::webapp`.

mod api;
mod pages;
mod products;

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
        },
        NavLink {
            label: "Products",
            href: "/products",
        },
    ],
    broker_token: "APP_TOKEN",
    admins_only: false,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run_with_api(
        &APP,
        pages::routes(),
        pages::api_routes()
            .merge(api::routes())
            .merge(products::routes()),
    )
    .await
}
