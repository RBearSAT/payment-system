//! NACHA (ACH) files: fixed 94-character records, in blocks of 10.
//!
//! ```text
//! 1  File header
//! 5  Batch header        (one batch per file, service class 200: debits and credits)
//! 6  Entry detail        × 2 per instruction: debit the debtor, credit the creditor
//! 8  Batch control
//! 9  File control
//! 9999…                  padding to a multiple of 10 records
//! ```
//!
//! Each instruction becomes a debit entry from the debtor's account and a credit entry
//! to the creditor's, so the file balances. The Bank's own accounts (ACC-) are entries at
//! its own routing number. Transaction codes come from the account type: checking 27
//! (debit) / 22 (credit), savings 37 / 32; the Bank's credit cards post like checking.
//! SEC code PPD.
//!
//! The individual ID is our instruction (`PI12`), or for a bill payment the customer's
//! account number with the biller, so the biller knows whose bill is paid.

use chrono::{DateTime, Utc};
use common::accounts::UsAccountType;
use zeroize::Zeroizing;

use super::{
    OpenedItem, OpenedParty, Originator, bank_text, next_business_day, push_digits, push_left,
    push_number,
};

const RECORD_LEN: usize = 94;
const BLOCKING_FACTOR: usize = 10;

pub fn build(
    batch_id: i64,
    items: &[OpenedItem],
    o: &Originator,
    now: DateTime<Utc>,
) -> Result<Zeroizing<String>, String> {
    let records = 4 + items.len() * 2;
    let blocks = records.div_ceil(BLOCKING_FACTOR);
    // Sized up front, so the buffer never reallocates (which would leave an unwiped copy).
    let mut out = Zeroizing::new(String::with_capacity(
        blocks * BLOCKING_FACTOR * (RECORD_LEN + 1),
    ));
    let odfi8 = o
        .ach_odfi_routing
        .get(..8)
        .ok_or("ACH_ODFI_ROUTING must be 9 digits")?;
    let company_name = bank_text(&o.name, "");
    let effective = next_business_day(now.date_naive());

    // ---- 1: file header ----
    let start = out.len();
    out.push('1');
    out.push_str("01"); // priority code
    out.push(' ');
    push_digits(&mut out, &o.ach_odfi_routing, 9)?; // immediate destination
    push_left(&mut out, &o.ach_company_id, 10); // immediate origin
    out.push_str(&now.format("%y%m%d%H%M").to_string()); // creation date + time
    out.push('A'); // file id modifier
    out.push_str("094"); // record size
    out.push_str("10"); // blocking factor
    out.push('1'); // format code
    push_left(&mut out, &bank_text(&o.ach_odfi_name, ""), 23);
    push_left(&mut out, &company_name, 23);
    push_number(&mut out, batch_id % 100_000_000, 8)?; // reference code
    end_record(&mut out, start)?;

    // ---- 5: batch header ----
    let start = out.len();
    out.push('5');
    out.push_str("200"); // mixed debits and credits
    push_left(&mut out, &company_name, 16);
    push_left(&mut out, "", 20); // discretionary data
    push_left(&mut out, &o.ach_company_id, 10);
    out.push_str("PPD");
    push_left(&mut out, "TRANSFER", 10); // entry description
    out.push_str(&now.format("%y%m%d").to_string()); // descriptive date
    out.push_str(&effective.format("%y%m%d").to_string()); // effective entry date
    push_left(&mut out, "", 3); // settlement date: filled in by the ACH operator
    out.push('1'); // originator status code
    out.push_str(odfi8);
    push_number(&mut out, 1, 7)?; // batch number
    end_record(&mut out, start)?;

    // ---- 6: entries ----
    let mut entry_hash: i64 = 0;
    let (mut debits, mut credits) = (0i64, 0i64);
    let mut trace: i64 = 0;
    for item in items {
        let i = &item.instruction;
        if i.currency != "USD" {
            return Err(format!("instruction {} isn't in USD", i.id));
        }
        for (party, is_debit) in [(&item.debtor, true), (&item.creditor, false)] {
            trace += 1;
            entry_hash += entry(
                &mut out,
                party,
                is_debit,
                i.amount_minor,
                i.id,
                odfi8,
                trace,
            )?;
            if is_debit {
                debits += i.amount_minor;
            } else {
                credits += i.amount_minor;
            }
        }
    }
    let entry_count = trace;
    let entry_hash = entry_hash % 10_000_000_000;

    // ---- 8: batch control ----
    let start = out.len();
    out.push('8');
    out.push_str("200");
    push_number(&mut out, entry_count, 6)?;
    push_number(&mut out, entry_hash, 10)?;
    push_number(&mut out, debits, 12)?;
    push_number(&mut out, credits, 12)?;
    push_left(&mut out, &o.ach_company_id, 10);
    push_left(&mut out, "", 19); // message authentication code
    push_left(&mut out, "", 6); // reserved
    out.push_str(odfi8);
    push_number(&mut out, 1, 7)?;
    end_record(&mut out, start)?;

    // ---- 9: file control ----
    let start = out.len();
    out.push('9');
    push_number(&mut out, 1, 6)?; // batch count
    push_number(
        &mut out,
        i64::try_from(blocks).map_err(|_| "too many entries for one file")?,
        6,
    )?;
    push_number(&mut out, entry_count, 8)?;
    push_number(&mut out, entry_hash, 10)?;
    push_number(&mut out, debits, 12)?;
    push_number(&mut out, credits, 12)?;
    push_left(&mut out, "", 39);
    end_record(&mut out, start)?;

    // ---- padding ----
    for _ in records..blocks * BLOCKING_FACTOR {
        out.extend(std::iter::repeat_n('9', RECORD_LEN));
        out.push('\n');
    }
    Ok(out)
}

/// Write one entry detail record. Returns the 8-digit receiving bank id, for the entry
/// hash.
fn entry(
    out: &mut String,
    p: &OpenedParty,
    is_debit: bool,
    amount_minor: i64,
    instruction_id: i64,
    odfi8: &str,
    trace: i64,
) -> Result<i64, String> {
    let details = &p.party.details;
    let routing = details
        .routing_number
        .as_deref()
        .filter(|r| r.len() == 9)
        .ok_or_else(|| format!("{} has no routing number", p.party.account_ref))?;
    let account_type = match (details.account_type, p.party.kind) {
        (None, common::accounts::AccountKind::CreditCard) => Some(UsAccountType::Checking),
        (t, _) => t,
    };
    let code = match (account_type, is_debit) {
        (Some(UsAccountType::Checking), false) => "22",
        (Some(UsAccountType::Checking), true) => "27",
        (Some(UsAccountType::Savings), false) => "32",
        (Some(UsAccountType::Savings), true) => "37",
        (None, _) => return Err(format!("{} has no account type", p.party.account_ref)),
    };
    let number = p.number.expose();
    if number.len() > 17 {
        return Err(format!(
            "{}'s account number is too long for ACH",
            p.party.account_ref
        ));
    }

    let start = out.len();
    out.push('6');
    out.push_str(code);
    out.push_str(&routing[..8]); // receiving bank
    out.push_str(&routing[8..]); // its check digit
    push_left(out, number, 17);
    push_number(out, amount_minor, 10)?;
    match &p.customer_number {
        // individual id: the customer's number with the biller...
        Some(n) => push_left(out, n.expose(), 15),
        // ...or our instruction
        None => push_left(out, &format!("PI{instruction_id}"), 15),
    }
    push_left(out, &bank_text(&p.party.name, ""), 22);
    push_left(out, "", 2); // discretionary data
    out.push('0'); // no addenda
    out.push_str(odfi8);
    push_number(out, trace, 7)?;
    end_record(out, start)?;
    routing[..8]
        .parse()
        .map_err(|_| "routing number isn't numeric".to_string())
}

fn end_record(out: &mut String, start: usize) -> Result<(), String> {
    let len = out.len() - start;
    if len != RECORD_LEN {
        return Err(format!(
            "internal error: a NACHA record came out {len} characters long"
        ));
    }
    out.push('\n');
    Ok(())
}

#[cfg(test)]
mod tests {
    use common::{accounts::UsAccountType::*, instructions::Rail};

    use super::*;
    use crate::files::test_data::*;

    fn file() -> Zeroizing<String> {
        let items = vec![
            item(
                41,
                Rail::Ach,
                12_550,
                "USD",
                "Invoice 42",
                us(
                    "ACC-00001001",
                    "Jane Doe",
                    "021000021",
                    "123456789",
                    Checking,
                ),
                us(
                    "ACC-00001002",
                    "Acme Supplies Inc",
                    "011000015",
                    "5550001",
                    Savings,
                ),
            ),
            item(
                42,
                Rail::Ach,
                99,
                "USD",
                "",
                us(
                    "ACC-00001002",
                    "Acme Supplies Inc",
                    "011000015",
                    "5550001",
                    Savings,
                ),
                us(
                    "ACC-00001001",
                    "Jane Doe",
                    "021000021",
                    "123456789",
                    Checking,
                ),
            ),
        ];
        build(7, &items, &originator(), now()).unwrap()
    }

    #[test]
    fn every_record_is_94_characters_in_blocks_of_ten() {
        let f = file();
        let lines: Vec<&str> = f.lines().collect();
        assert_eq!(lines.len(), 10, "8 records padded to one block");
        for l in &lines {
            assert_eq!(l.len(), 94, "{l:?}");
        }
        assert!(lines[8].chars().all(|c| c == '9'));
        assert_eq!(lines[0].chars().next(), Some('1'));
        assert_eq!(lines[1].chars().next(), Some('5'));
        assert_eq!(lines[6].chars().next(), Some('8'));
        assert_eq!(lines[7].chars().next(), Some('9'));
    }

    /// Checked field by field against the NACHA record layouts (see the module docs).
    #[test]
    fn golden_records() {
        let f = file();
        let lines: Vec<&str> = f.lines().collect();
        assert_eq!(
            lines[0],
            "101 09100001912345678902611261015A094101TEST BANK              PAYMENT SYSTEM TEST    00000007"
        );
        assert_eq!(
            lines[1],
            "5200PAYMENT SYSTEM T                    1234567890PPDTRANSFER  261126261127   1091000010000001"
        );
        // #41: debit Jane's checking account $125.50 (27), credit Acme's savings (32).
        assert_eq!(
            lines[2],
            "627021000021123456789        0000012550PI41           JANE DOE                0091000010000001"
        );
        assert_eq!(
            lines[3],
            "6320110000155550001          0000012550PI41           ACME SUPPLIES INC       0091000010000002"
        );
        // #42 the other way: debit savings (37), credit checking (22).
        assert_eq!(&lines[4][..3], "637");
        assert_eq!(&lines[5][..3], "622");
    }

    #[test]
    fn control_totals_balance() {
        let f = file();
        let lines: Vec<&str> = f.lines().collect();
        let batch_control = lines[6];
        // 4 entries; entry hash = 2 × (02100002 + 01100001) = 06400006.
        assert_eq!(&batch_control[4..10], "000004");
        assert_eq!(&batch_control[10..20], "0006400006");
        assert_eq!(&batch_control[20..32], "000000012649", "debits");
        assert_eq!(&batch_control[32..44], "000000012649", "credits");
        let file_control = lines[7];
        assert_eq!(&file_control[1..7], "000001", "batches");
        assert_eq!(&file_control[7..13], "000001", "blocks");
        assert_eq!(&file_control[13..21], "00000004", "entries");
        assert_eq!(&file_control[21..31], "0006400006");
    }

    #[test]
    fn a_bill_payment_carries_the_customer_number() {
        use common::{accounts::AccountKind, sensitive::Sensitive};
        let mut biller = us(
            "BIL-00001009",
            "City Power",
            "021000021",
            "555000111",
            UsAccountType::Checking,
        );
        biller.party.kind = AccountKind::Biller;
        biller.customer_number = Some(Sensitive::new("98765X"));
        let mut card = us(
            "ACC-00001001",
            "Jane Doe",
            "091000019",
            "9202611000000014",
            UsAccountType::Checking,
        );
        // The Bank's own credit card: no account type of its own, posts as checking.
        card.party.kind = AccountKind::CreditCard;
        card.party.details.account_type = None;
        let items = vec![item(9, Rail::Ach, 4_200, "USD", "bill", card, biller)];
        let f = build(9, &items, &originator(), now()).unwrap();
        let lines: Vec<&str> = f.lines().collect();
        assert_eq!(
            &lines[2][1..3],
            "27",
            "debit from the card account, as checking"
        );
        assert_eq!(&lines[2][39..54], "PI9            ");
        assert_eq!(&lines[3][1..3], "22");
        assert_eq!(
            &lines[3][39..54],
            "98765X         ",
            "the biller's customer number"
        );
        assert_eq!(
            &lines[3][12..29],
            "555000111        ",
            "into the biller's bank account"
        );
    }

    #[test]
    fn refuses_non_usd() {
        let items = vec![item(
            1,
            Rail::Ach,
            100,
            "EUR",
            "",
            us("ACC-1", "A", "021000021", "123456789", Checking),
            us("ACC-2", "B", "021000021", "987654321", Checking),
        )];
        assert!(build(7, &items, &originator(), now()).is_err());
    }
}
