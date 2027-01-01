//! Everything that makes payment instructions, in one service: three apps, each under its
//! own base with its own page, header and Bank home card. It talks only to the Payment
//! Broker, never to the database; the header, connectivity and error pages come from
//! `common::webapp`, and the instruction pages from `common::instruction_pages`.
//!
//! | App            | Base                    | What                                               |
//! |----------------|-------------------------|----------------------------------------------------|
//! | Funds Transfer | `/money/transfers`      | payments and transfers at `/v1/instructions`, where the Broker works out which a new one is: a transfer when both accounts belong to one person, a payment otherwise |
//! | Disbursements  | `/money/disbursements`  | money the Bank pays out (refunds, payroll, loan payouts) |
//! | Bill Payment   | `/money/bill-payments`  | paying bills, the bills people pay, and the directory of billers ([`bills`], [`bill_api`]) |
//!
//! Funds Transfer replaced the separate Payments and Transfers apps, and was called
//! Instructions (at `/money/instructions`) before; the Bank sends those old paths here.
//! Disbursements and Bill Payment were services of their own until they moved in here.

mod bill_api;
mod bills;

use common::{
    instruction_pages::{self, InstructionPages},
    instructions::{Collection, InstructionKind},
    webapp::{self, AppInfo, NavLink, Served},
};

static TRANSFERS: AppInfo = AppInfo {
    name: "Funds Transfer",
    slug: "transfers",
    base: "/money/transfers",
    description: "Move money between your own accounts, or pay someone at this Bank, at another bank or abroad.",
    nav: &[NavLink {
        label: "Funds Transfer",
        href: "",
        admin_only: false,
    }],
    broker_token: "INSTRUCTION_TOKEN",
    admins_only: false,
};

static TRANSFER_PAGES: InstructionPages = InstructionPages {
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
        href: "/accounts/external",
        admin_only: false,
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

static DISBURSEMENTS: AppInfo = AppInfo {
    name: "Disbursements",
    slug: "disbursements",
    base: "/money/disbursements",
    description: "Pay money out: refunds, payroll, loan payouts.",
    nav: &[NavLink {
        label: "Disbursements",
        href: "",
        admin_only: false,
    }],
    broker_token: "INSTRUCTION_TOKEN",
    admins_only: true,
};

static DISBURSEMENT_PAGES: InstructionPages = InstructionPages {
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
    form_note: "Every disbursement involves at least one of this Bank's own accounts (ACC-). \
        Between two of them it's booked at once; to or from a US bank it goes by ACH, in USD; to \
        a bank account abroad by Bacs, SEPA or wire through the Bank's correspondent bank, in the \
        payee's currency, at a rate you're shown and confirm first, for a flat fee \
        (wire $25.00, Bacs or SEPA $5.00) on top. Only deposit accounts are \
        offered, and both must be active.",
};

static BILL_PAYMENT: AppInfo = AppInfo {
    name: "Bill Payment",
    slug: "bill-payments",
    base: "/money/bill-payments",
    description: "Pay bills and credit cards from your accounts at this Bank.",
    nav: &[
        NavLink {
            label: "Pay a bill",
            href: "",
            admin_only: false,
        },
        NavLink {
            label: "My bills",
            href: "/bills",
            admin_only: false,
        },
        NavLink {
            label: "Billers",
            href: "/billers",
            admin_only: false,
        },
    ],
    broker_token: "INSTRUCTION_TOKEN",
    admins_only: false,
};

static BILL_PAGES: InstructionPages = InstructionPages {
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
        admin_only: false,
    }),
    form_note: "Bills are paid from your deposit accounts at this Bank (ACC-), in USD. A biller \
        with bank details is paid by ACH; one with only a mailing address, by check. A credit \
        card from this Bank is paid by book, at once. Add the bills you pay under \
        [My bills](/money/bill-payments/bills); to move money to or from another \
        bank, use [Funds Transfer](/money/transfers).",
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use common::instruction_api::routes;
    webapp::run_apps(vec![
        Served::api(&TRANSFERS, routes(&TRANSFER_PAGES)),
        Served::api(&DISBURSEMENTS, routes(&DISBURSEMENT_PAGES)),
        Served::api(&BILL_PAYMENT, bill_api::routes().merge(routes(&BILL_PAGES))),
    ])
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_plain_text() {
        for pages in [&TRANSFER_PAGES, &DISBURSEMENT_PAGES, &BILL_PAGES] {
            assert!(
                instruction_pages::note_is_plain(pages.form_note),
                "{}",
                pages.form_note
            );
        }
        assert!(
            BILL_PAGES
                .form_note
                .contains("[My bills](/money/bill-payments/bills)")
        );
    }
}
