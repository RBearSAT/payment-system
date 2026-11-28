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
    from: instruction_pages::bank_or_external,
    to: instruction_pages::bank_or_external,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webapp::run(&APP, instruction_pages::routes(&PAGES)).await
}
