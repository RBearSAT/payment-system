//! External accounts, under Account Management: the EXT- funding accounts (other US banks, foreign
//! banks) that the Bank's own accounts pay and are paid by in Funds Transfer. Bills and
//! billers are in Bill Payment. It talks only to the Payment Broker, never to the
//! database. Its pages
//! are in `pages.rs` and `templates/`; the header, connectivity and error pages come
//! from the shared shell in `common::webapp`.

mod api;
mod pages;

use common::webapp::{self, AppInfo, NavLink};

static APP: AppInfo = AppInfo {
    name: "External accounts",
    slug: "external-accounts",
    base: "/accounts/external",
    description: "Accounts at other banks, in the US and abroad, that money moves to and from in Funds Transfer.",
    nav: &[NavLink {
        label: "External accounts",
        href: "",
        admin_only: false,
    }],
    broker_token: "EXTERNAL_ACCOUNT_TOKEN",
    admins_only: false,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run_with_api(&APP, pages::routes(), api::routes()).await
}
