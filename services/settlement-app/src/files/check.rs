//! Check files (CSV): one row per check to print and mail. The Bank writes each check
//! from its own account, so no customer's account number is in the file; the payer's
//! reference (`debtor_ref`) says whose money it is.
//!
//! Each row has the check's number (`instruction_id`: unique, and how its result is
//! recorded), its date (the file's), the payee's name and mailing address, the amount
//! in dollars, and the customer's account number with the biller as the memo line, so
//! the biller knows whose bill it pays. A person prints and posts them, then records
//! each one's result on the Settlement page.
//!
//! Text that could be read as a spreadsheet formula is prefixed with `'` (see `card`).

use chrono::{DateTime, Utc};
use zeroize::Zeroizing;

use super::{OpenedItem, card::field, decimal_2};

const COLUMNS: [&str; 14] = [
    "batch_id",
    "check_number",
    "check_date",
    "amount",
    "currency",
    "payee_name",
    "address_line1",
    "address_line2",
    "city",
    "state",
    "postal_code",
    "memo",
    "debtor_ref",
    "reference",
];

pub fn build(
    batch_id: i64,
    items: &[OpenedItem],
    now: DateTime<Utc>,
) -> Result<Zeroizing<String>, String> {
    let mut out = Zeroizing::new(String::with_capacity(200 + items.len() * 200));
    out.push_str(&COLUMNS.join(","));
    out.push('\n');
    let date = now.format("%Y-%m-%d").to_string();
    for item in items {
        let i = &item.instruction;
        if i.currency != "USD" {
            return Err(format!(
                "instruction {}: checks are in USD, not {}",
                i.id, i.currency
            ));
        }
        let Some(payee) = &item.creditor.party.payee else {
            return Err(format!(
                "instruction {} has no mailing address to send a check to",
                i.id
            ));
        };
        let Some(memo) = &item.creditor.customer_number else {
            return Err(format!(
                "instruction {} has no account number for the memo",
                i.id
            ));
        };
        let a = &payee.address;
        out.push_str(&batch_id.to_string());
        out.push(',');
        out.push_str(&i.id.to_string());
        out.push(',');
        out.push_str(&date);
        out.push(',');
        out.push_str(&decimal_2(i.amount_minor));
        out.push(',');
        out.push_str(&i.currency);
        for text in [
            &payee.name,
            &a.line1,
            &a.line2,
            &a.city,
            &a.state,
            &a.postal_code,
        ] {
            out.push(',');
            field(&mut out, text);
        }
        out.push(',');
        // Validated letters and digits: nothing to escape.
        out.push_str(memo.expose());
        out.push(',');
        field(&mut out, &item.debtor.party.account_ref);
        out.push(',');
        field(&mut out, &i.reference);
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_data::{item, now, party};
    use common::{
        accounts::{AccountDetails, AccountKind},
        billers::MailingAddress,
        instructions::Rail,
        sensitive::Sensitive,
        settlement::CheckPayee,
    };

    fn bill(name: &str) -> crate::files::OpenedParty {
        let mut p = party(
            "BIL-00000001",
            "Water",
            AccountKind::Biller,
            AccountDetails::default(),
            "",
        );
        p.party.payee = Some(CheckPayee {
            name: name.into(),
            address: MailingAddress {
                line1: "8 Reservoir Rd".into(),
                line2: "Suite 2".into(),
                city: "Lakeview".into(),
                state: "OR".into(),
                postal_code: "97630".into(),
            },
        });
        p.customer_number = Some(Sensitive::new("AB1234"));
        p
    }

    fn deposit() -> crate::files::OpenedParty {
        party(
            "ACC-00001001",
            "Jane",
            AccountKind::Deposit,
            AccountDetails::default(),
            "0123456789",
        )
    }

    #[test]
    fn a_row_per_check_with_address_and_memo() {
        let i = item(
            1,
            Rail::Check,
            12_345,
            "USD",
            "=HYPERLINK(1)",
            deposit(),
            bill("Clearwater, Inc"),
        );
        let f = build(9, &[i], now()).unwrap();
        let lines: Vec<&str> = f.lines().collect();
        assert_eq!(lines[0], COLUMNS.join(","));
        assert_eq!(
            lines[1],
            format!(
                "9,{},{},123.45,USD,\"Clearwater, Inc\",8 Reservoir Rd,Suite 2,Lakeview,OR,97630,AB1234,ACC-00001001,'=HYPERLINK(1)",
                1,
                now().format("%Y-%m-%d")
            )
        );
        assert!(
            !f.contains("0123456789"),
            "the payer's own number isn't on a check"
        );
    }

    #[test]
    fn refuses_a_check_with_nowhere_to_go() {
        let mut no_address = bill("Water");
        no_address.party.payee = None;
        let i = item(1, Rail::Check, 100, "USD", "x", deposit(), no_address);
        assert!(build(1, &[i], now()).is_err());
        let i = item(1, Rail::Check, 100, "EUR", "x", deposit(), bill("Water"));
        assert!(build(1, &[i], now()).is_err());
    }
}
