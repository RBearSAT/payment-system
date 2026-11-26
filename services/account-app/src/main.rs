//! Accounts web app. It talks only to the Payment Broker, never to the database.
//! For now it runs the shared connectivity page from `common::webapp`.

use common::webapp::{self, AppInfo};

static APP: AppInfo = AppInfo {
    name: "Accounts",
    slug: "accounts",
    description: "Open and manage accounts.",
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP).await
}
