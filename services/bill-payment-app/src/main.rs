//! Bill Payment: everything about paying bills, in three tabs.
//!
//! - **Pay a bill** (`/`): one of the Bank's own deposit accounts (ACC-) paying a bill.
//!   A bill (BIL-) is paid to its biller, by ACH or by check, with the customer's number;
//!   one of the Bank's own credit cards is paid by book, at once. These are the shared
//!   instruction pages (`common::instruction_pages`) set up for bill payments.
//! - **My bills** (`/bills`): the bills a person pays (an admin: everyone's), and adding
//!   one by finding its biller in the directory.
//! - **Billers** (`/billers`): the directory of billers, and adding one (`bills.rs`).
//!
//! Accounts at other banks (EXT-) are never offered here: they move money in Funds
//! Transfer. It talks only to the Payment Broker, never to the database.

mod api;
mod bills;

use common::{
    instruction_pages::{self, InstructionPages},
    instructions::{Collection, InstructionKind},
    webapp::{self, AppInfo, NavLink},
};

static APP: AppInfo = AppInfo {
    name: "Bill Payment",
    slug: "bill-payments",
    base: "/money/bill-payments",
    description: "Pay bills and credit cards from your accounts at this Bank.",
    nav: &[
        NavLink {
            label: "Pay a bill",
            href: "",
        },
        NavLink {
            label: "My bills",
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

static PAGES: InstructionPages = InstructionPages {
    collection: Collection::Of(InstructionKind::BillPayment),
    slug: "bill-payments",
    noun: "Bill payment",
    plural: "Pay a bill",
    from_label: "Pay from",
    to_label: "Bill",
    reference_placeholder: "e.g. November electricity",
    from: instruction_pages::pays_bills,
    to: instruction_pages::is_a_bill,
    add_account: Some(NavLink {
        label: "Add a bill",
        href: "/money/bill-payments/bills?add=1#open",
    }),
    form_note: "Bills are paid from your deposit accounts at this Bank (ACC-), in USD. A biller \
        with bank details is paid by ACH; one with only a mailing address, by check. A credit \
        card from this Bank is paid by book, at once. Add the bills you pay under \
        <a href=\"/money/bill-payments/bills\">My bills</a>; to move money to or from another \
        bank, use <a href=\"/money/transfers\">Funds Transfer</a>.",
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run_with_api(
        &APP,
        instruction_pages::routes(&PAGES).merge(bills::routes()),
        api::routes().merge(common::instruction_api::routes(&PAGES)),
    )
    .await
}
