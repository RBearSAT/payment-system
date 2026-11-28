//! Bill payments: one of the Bank's own deposit accounts (ACC-) paying a bill. A bill
//! (BIL-) is paid to its biller, by ACH or by check, with the customer's number; one of
//! the Bank's own credit cards is paid by book, at once. Its pages are
//! the shared instruction pages (`common::instruction_pages`) set up for bill payments;
//! it talks only to the Payment Broker, never to the database.

use common::{
    instruction_pages::{self, InstructionPages},
    instructions::{Collection, InstructionKind},
    webapp::{self, AppInfo, NavLink},
};

static APP: AppInfo = AppInfo {
    name: "Bill payments",
    slug: "bill-payments",
    base: "/money/bill-payments",
    description: "Pay bills and credit cards from the Bank's own accounts.",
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
    to_label: "Bill",
    reference_placeholder: "e.g. November electricity",
    from: instruction_pages::pays_bills,
    to: instruction_pages::is_a_bill,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, instruction_pages::routes(&PAGES)).await
}
