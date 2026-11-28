//! Instructions web app: payments and transfers in one place. It talks only to the
//! Payment Broker, never to the database. Its pages are the shared instruction pages
//! (`common::instruction_pages`) set up for `/v1/instructions`, where the Broker works out
//! which a new one is: a transfer when both accounts belong to one person, a payment
//! otherwise. The header, connectivity and error pages come from `common::webapp`.
//!
//! It replaced the separate Payments and Transfers apps; the Bank sends their old paths
//! (`/money/payments`, `/money/transfers`) here.

use common::{
    instruction_pages::{self, InstructionPages},
    instructions::Collection,
    webapp::{self, AppInfo, NavLink},
};

static APP: AppInfo = AppInfo {
    name: "Instructions",
    slug: "instructions",
    base: "/money/instructions",
    description: "Pay someone or move money between your own accounts.",
    nav: &[NavLink {
        label: "Instructions",
        href: "",
    }],
    broker_token: "APP_TOKEN",
    admins_only: false,
};

static PAGES: InstructionPages = InstructionPages {
    collection: Collection::Instructions,
    slug: "instructions",
    noun: "Instruction",
    plural: "Instructions",
    from_label: "From account",
    to_label: "To account",
    reference_placeholder: "e.g. Invoice 42, or Monthly savings",
    from_families: instruction_pages::BANK_AND_EXTERNAL,
    to_families: instruction_pages::BANK_AND_EXTERNAL,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, instruction_pages::routes(&PAGES)).await
}
