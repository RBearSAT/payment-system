//! Transfers web app. It talks only to the Payment Broker, never to the database.
//! Its pages are the shared instruction pages (`common::instruction_pages`) set up for
//! transfers; the header, connectivity and error pages come from `common::webapp`.

use common::{
    instruction_pages::{self, InstructionPages},
    instructions::InstructionKind,
    webapp::{self, AppInfo, NavLink},
};

static APP: AppInfo = AppInfo {
    name: "Transfers",
    slug: "transfers",
    base: "/money/transfers",
    description: "Move money between accounts.",
    nav: &[NavLink {
        label: "Transfers",
        href: "",
    }],
    broker_token: "APP_TOKEN",
    admins_only: false,
};

static PAGES: InstructionPages = InstructionPages {
    kind: InstructionKind::Transfer,
    slug: "transfers",
    noun: "Transfer",
    plural: "Transfers",
    from_label: "From account",
    to_label: "To account",
    reference_placeholder: "e.g. Monthly savings",
    from_families: instruction_pages::BANK_AND_EXTERNAL,
    to_families: instruction_pages::BANK_AND_EXTERNAL,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, instruction_pages::routes(&PAGES)).await
}
