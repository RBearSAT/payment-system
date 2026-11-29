//! Disbursements: money the Bank pays out (refunds, payroll, loan payouts). Its pages
//! are the shared instruction pages (`common::instruction_pages`) set up for
//! disbursements; it talks only to the Payment Broker, never to the database.

use common::{
    instruction_pages::{self, InstructionPages},
    instructions::{Collection, InstructionKind},
    webapp::{self, AppInfo, NavLink},
};

static APP: AppInfo = AppInfo {
    name: "Disbursements",
    slug: "disbursements",
    base: "/money/disbursements",
    description: "Pay money out: refunds, payroll, loan payouts.",
    nav: &[NavLink {
        label: "Disbursements",
        href: "",
    }],
    broker_token: "APP_TOKEN",
    admins_only: false,
};

static PAGES: InstructionPages = InstructionPages {
    collection: Collection::Of(InstructionKind::Disbursement),
    slug: "disbursements",
    noun: "Disbursement",
    plural: "Disbursements",
    from_label: "Paid from",
    to_label: "Paid to",
    reference_placeholder: "e.g. Refund for order 1001",
    from: instruction_pages::deposit_accounts,
    to: instruction_pages::deposit_accounts,
    add_account: None,
    form_note: "Every disbursement involves at least one of this Bank's own accounts (ACC-).         Between two of them it's booked at once; to or from a US bank it goes by ACH, in USD; to         a bank account abroad by Bacs, SEPA or wire through the Bank's correspondent bank, in the         payee's currency, at a rate you're shown and confirm first, for a flat fee         (wire $25.00, Bacs or SEPA $5.00) on top. Only deposit accounts are         offered, and both must be active.",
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
