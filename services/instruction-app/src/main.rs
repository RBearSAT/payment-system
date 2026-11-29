//! Funds Transfer: payments and transfers in one place. It talks only to the Payment
//! Broker, never to the database. Its pages are the shared instruction pages
//! (`common::instruction_pages`) set up for `/v1/instructions`, where the Broker works out
//! which a new one is: a transfer when both accounts belong to one person, a payment
//! otherwise. The header, connectivity and error pages come from `common::webapp`.
//!
//! It replaced the separate Payments and Transfers apps, and was called Instructions
//! (at `/money/instructions`) before; the Bank sends those old paths here. Bills are paid
//! in Bill Payment, not here.

use common::{
    instruction_pages::{self, InstructionPages},
    instructions::Collection,
    webapp::{self, AppInfo, NavLink},
};

static APP: AppInfo = AppInfo {
    name: "Funds Transfer",
    slug: "transfers",
    base: "/money/transfers",
    description: "Move money between your own accounts, or pay someone at this Bank, at another bank or abroad.",
    nav: &[NavLink {
        label: "Funds Transfer",
        href: "",
    }],
    broker_token: "APP_TOKEN",
    admins_only: false,
};

static PAGES: InstructionPages = InstructionPages {
    collection: Collection::Instructions,
    slug: "transfers",
    noun: "Transfer",
    plural: "Funds Transfer",
    from_label: "From account",
    to_label: "To account",
    reference_placeholder: "e.g. Invoice 42, or Monthly savings",
    from: instruction_pages::deposit_accounts,
    to: instruction_pages::deposit_accounts,
    add_account: Some(NavLink {
        label: "Add an account at another bank",
        href: "/money/accounts",
    }),
    form_note: "Between two of your own accounts it's a transfer; to anyone else it's a payment. \
        Only deposit accounts move money here: your accounts at this Bank (ACC-) and accounts at \
        other banks (EXT-). Every transfer involves at least one account at this Bank. Between two \
        of them it's booked at once; to or from a US bank it goes by ACH, in USD. To pay someone, \
        even at this Bank, add them under External accounts with their routing and account \
        numbers: at this Bank's routing number it's booked into their account at once. Accounts \
        abroad only receive: they're paid by Bacs, SEPA or wire through the Bank's correspondent \
        bank, in the payee's currency, at a rate you're shown and confirm first, for a flat fee \
        (wire $25.00, Bacs or SEPA $5.00) on top. Bills and credit cards are paid in Bill \
        Payment.",
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run_with_api(
        &APP,
        instruction_pages::routes(&PAGES),
        common::instruction_api::routes(&PAGES),
    )
    .await
}
