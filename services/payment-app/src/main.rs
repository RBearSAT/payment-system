//! Payments web app. It talks only to the Payment Broker, never to the database.
//! Pages are in `pages.rs`; the header, connectivity page and error pages come from
//! the shared shell in `common::webapp`.

mod pages;

use common::webapp::{self, AppInfo, NavLink};

static APP: AppInfo = AppInfo {
    name: "Payments",
    slug: "payments",
    description: "Create and track payments.",
    nav: &[NavLink {
        label: "Payments",
        href: "/",
    }],
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, pages::routes()).await
}
