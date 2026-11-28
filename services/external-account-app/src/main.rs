//! External accounts, under Money: the EXT- funding accounts (other US banks, foreign
//! banks, cards issued elsewhere) that the Bank's own accounts pay and are paid by, the
//! BIL- bills they pay, and the directory of billers those bills are with. It talks only to the Payment Broker, never to the database. Its pages
//! are in `pages.rs` and `templates/`; the header, connectivity and error pages come
//! from the shared shell in `common::webapp`.

mod pages;

use common::webapp::{self, AppInfo, NavLink};

static APP: AppInfo = AppInfo {
    name: "External accounts",
    slug: "external-accounts",
    base: "/money/accounts",
    description: "The accounts at other banks, cards and billers that money moves to and from.",
    nav: &[
        NavLink {
            label: "Funding",
            href: "",
        },
        NavLink {
            label: "Bills",
            href: "/bills",
        },
        NavLink {
            label: "Billers",
            href: "/billers",
        },
    ],
    broker_token: "APP_TOKEN",
    admins_only: false,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, pages::routes()).await
}
