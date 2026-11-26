//! Transfers web app. It talks only to the Payment Broker, never to the database.
//! For now it runs the shared connectivity page from `common::webapp`.

use common::webapp::{self, AppInfo};

static APP: AppInfo = AppInfo {
    name: "Transfers",
    slug: "transfers",
    description: "Move money between accounts.",
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP).await
}
