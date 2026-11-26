//! Accounts web app. It talks only to the Payment Broker, never to the database.
//! Its pages are in `pages.rs` (accounts), `routing.rs` (the routing directory) and
//! `templates/`; the header, connectivity and error pages come from the shared shell in
//! `common::webapp`.

mod pages;
mod routing;

use common::webapp::{self, AppInfo, NavLink};

static APP: AppInfo = AppInfo {
    name: "Accounts",
    slug: "accounts",
    description: "Open and manage accounts.",
    nav: &[
        NavLink {
            label: "Accounts",
            href: "/",
        },
        NavLink {
            label: "Routing directory",
            href: "/routing",
        },
    ],
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, pages::routes().merge(routing::routes())).await
}
