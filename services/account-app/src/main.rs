//! Accounts web app. It talks only to the Payment Broker, never to the database.
//! It has no pages of its own yet: `/` goes to the shared connectivity page.

use common::webapp::{self, AppInfo};

static APP: AppInfo = AppInfo {
    name: "Accounts",
    slug: "accounts",
    description: "Open and manage accounts.",
    nav: &[],
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, webapp::connectivity_home()).await
}
