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
    description: "Move money between accounts.",
    nav: &[NavLink {
        label: "Transfers",
        href: "/",
    }],
};

static PAGES: InstructionPages = InstructionPages {
    kind: InstructionKind::Transfer,
    slug: "transfers",
    noun: "Transfer",
    plural: "Transfers",
    from_label: "From account",
    from_placeholder: "e.g. ACC-CHECKING-1",
    to_label: "To account",
    to_placeholder: "e.g. ACC-SAVINGS-1",
    reference_placeholder: "e.g. Monthly savings",
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, instruction_pages::routes(&PAGES)).await
}
