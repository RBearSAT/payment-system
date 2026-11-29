//! Money: the hub. One page linking the Payments, Transfers, Accounts and Settlement apps, with each
//! one's live status and headline numbers, plus the Broker and database status.
//! Like every web app it talks only to the Broker (and checks the apps' /health).

mod activity;
mod hub;

use common::webapp::{self, AppInfo, NavLink};

static APP: AppInfo = AppInfo {
    name: "Money",
    slug: "money",
    base: "/money",
    description: "Every part of moving money in one place.",
    nav: &[
        NavLink {
            label: "Overview",
            href: "",
        },
        NavLink {
            label: "Activity",
            href: "/activity",
        },
    ],
    broker_token: "APP_TOKEN",
    admins_only: false,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let (hub_pages, hub_api) = hub::routes()?;
    webapp::run_with_api(
        &APP,
        hub_pages.merge(activity::routes()),
        hub_api.merge(activity::api_routes()),
    )
    .await
}
