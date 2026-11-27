//! Bill payments: one of the Bank's own accounts (ACC-) paying a biller (BIL-), by ACH
//! to the biller's bank account with the customer's number in the entry. Its pages are
//! the shared instruction pages (`common::instruction_pages`) set up for bill payments;
//! it talks only to the Payment Broker, never to the database.

use common::{
    accounts::AccountFamily,
    instruction_pages::{self, InstructionPages},
    instructions::{Collection, InstructionKind},
    webapp::{self, AppInfo, NavLink},
};

static APP: AppInfo = AppInfo {
    name: "Bill payments",
    slug: "bill-payments",
    base: "/money/bill-payments",
    description: "Pay bills from the Bank's own accounts.",
    nav: &[NavLink {
        label: "Bill payments",
        href: "",
    }],
    broker_token: "APP_TOKEN",
    admins_only: false,
};

static PAGES: InstructionPages = InstructionPages {
    collection: Collection::Of(InstructionKind::BillPayment),
    slug: "bill-payments",
    noun: "Bill payment",
    plural: "Bill payments",
    from_label: "Pay from",
    to_label: "Biller",
    reference_placeholder: "e.g. November electricity",
    from_families: &[AccountFamily::Bank],
    to_families: &[AccountFamily::Billing],
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, instruction_pages::routes(&PAGES)).await
}
