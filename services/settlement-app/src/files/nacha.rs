//! NACHA (ACH) files: fixed 94-character records, in blocks of 10.
//!
//! ```text
//! 1  File header
//! 5  Batch header        PPD (service class 200: debits and credits)
//! 6  Entry detail        payments and transfers: debit the debtor, credit the creditor;
//!                        bill payments: debit the payer
//! 8  Batch control
//! 5  Batch header        CIE (service class 220: credits only), when there are bill payments
//! 6  Entry detail        credit the biller
//! 8  Batch control
//! 9  File control
//! 9999…                  padding to a multiple of 10 records
//! ```
//!
//! Each instruction becomes a debit entry from the debtor's account and a credit entry
//! to the creditor's, so the file balances. The Bank's own accounts (ACC-) are entries
//! at its own routing number. Transaction codes come from the account type: checking 27
//! (debit) / 22 (credit), savings 37 / 32.
//!
//! **Payments and transfers** are SEC code PPD: the individual ID (15 characters) is our
//! instruction (`PI12`), then the account holder's name (22).
//!
//! **Bill payments** credit the biller in a CIE batch (customer-initiated entries), the
//! code for paying a biller. CIE takes credits only, so the payer's debit goes in the PPD
//! batch, with our instruction as its ID. In a CIE entry the two fields swap round: the payer's name (15), then the individual ID (22).
//! On the biller's entry that's the customer's account number with it, long enough for a
//! card number when the biller is a card issuer, so the biller knows whose bill is paid.

use chrono::{DateTime, Utc};
use common::accounts::UsAccountType;
use zeroize::Zeroizing;

use super::{
    OpenedItem, OpenedParty, Originator, bank_text, next_business_day, push_digits, push_left,
    push_number,
};

const RECORD_LEN: usize = 94;
const BLOCKING_FACTOR: usize = 10;

/// The two kinds of batch, by SEC code.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sec {
    /// Payments and transfers.
    Ppd,
    /// Bill payments: the creditor is a biller, with the customer's number.
    Cie,
}

impl Sec {
    fn code(self) -> &'static str {
        match self {
            Self::Ppd => "PPD",
            Self::Cie => "CIE",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Ppd => "TRANSFER",
            Self::Cie => "BILL PAY",
        }
    }

    fn service_class(self) -> &'static str {
        match self {
            Self::Ppd => "200", // debits and credits
            Self::Cie => "220", // credits only
        }
    }

    /// Which batch one side of an instruction goes in: a bill payment's credit to the
    /// biller is CIE, everything else PPD.
    fn of(item: &OpenedItem, is_debit: bool) -> Self {
        if !is_debit && item.creditor.customer_number.is_some() {
            Self::Cie
        } else {
            Self::Ppd
        }
    }
}

/// One side of an instruction (true: the debit), in the batch it goes in.
type Side<'a> = (&'a OpenedItem, bool);

/// What one batch adds up to, and the file over all of them.
#[derive(Default)]
struct Totals {
    entries: i64,
    hash: i64,
    debits: i64,
    credits: i64,
}

pub fn build(
    batch_id: i64,
    items: &[OpenedItem],
    o: &Originator,
    now: DateTime<Utc>,
) -> Result<Zeroizing<String>, String> {
    if let Some(i) = items.iter().find(|i| i.instruction.currency != "USD") {
        return Err(format!("instruction {} isn't in USD", i.instruction.id));
    }
    let batches: Vec<(Sec, Vec<Side<'_>>)> = [Sec::Ppd, Sec::Cie]
        .into_iter()
        .map(|sec| {
            let sides = items
                .iter()
                .flat_map(|i| [(i, true), (i, false)])
                .filter(|&(i, is_debit)| Sec::of(i, is_debit) == sec)
                .collect();
            (sec, sides)
        })
        .filter(|(_, sides): &(Sec, Vec<Side<'_>>)| !sides.is_empty())
        .collect();
    let records = 2 + batches.len() * 2 + items.len() * 2;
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

    let mut file = Totals::default();
    let mut trace: i64 = 0;
    for (n, (sec, sides)) in batches.iter().enumerate() {
        let batch_number = i64::try_from(n + 1).map_err(|_| "too many batches")?;

        // ---- 5: batch header ----
        let start = out.len();
        out.push('5');
        out.push_str(sec.service_class());
        push_left(&mut out, &company_name, 16);
        push_left(&mut out, "", 20); // discretionary data
        push_left(&mut out, &o.ach_company_id, 10);
        out.push_str(sec.code());
        push_left(&mut out, sec.description(), 10); // entry description
        out.push_str(&now.format("%y%m%d").to_string()); // descriptive date
        out.push_str(&effective.format("%y%m%d").to_string()); // effective entry date
        push_left(&mut out, "", 3); // settlement date: filled in by the ACH operator
        out.push('1'); // originator status code
        out.push_str(odfi8);
        push_number(&mut out, batch_number, 7)?;
        end_record(&mut out, start)?;

        // ---- 6: entries ----
        let mut batch = Totals::default();
        for &(item, is_debit) in sides {
            let i = &item.instruction;
            let party = if is_debit {
                &item.debtor
            } else {
                &item.creditor
            };
            trace += 1;
            let e = Entry {
                sec: *sec,
                is_debit,
                amount_minor: i.amount_minor,
                instruction_id: i.id,
                payer: &item.debtor.party.name,
                trace,
            };
            batch.hash += entry(&mut out, party, &e, odfi8)?;
            batch.entries += 1;
            if is_debit {
                batch.debits += i.amount_minor;
            } else {
                batch.credits += i.amount_minor;
            }
        }

        // ---- 8: batch control ----
        let start = out.len();
        out.push('8');
        out.push_str(sec.service_class());
        push_number(&mut out, batch.entries, 6)?;
        push_number(&mut out, batch.hash % 10_000_000_000, 10)?;
        push_number(&mut out, batch.debits, 12)?;
        push_number(&mut out, batch.credits, 12)?;
        push_left(&mut out, &o.ach_company_id, 10);
        push_left(&mut out, "", 19); // message authentication code
        push_left(&mut out, "", 6); // reserved
        out.push_str(odfi8);
        push_number(&mut out, batch_number, 7)?;
        end_record(&mut out, start)?;

        file.entries += batch.entries;
        file.hash += batch.hash;
        file.debits += batch.debits;
        file.credits += batch.credits;
    }

    // ---- 9: file control ----
    let start = out.len();
    out.push('9');
    push_number(
        &mut out,
        i64::try_from(batches.len()).map_err(|_| "too many batches")?,
        6,
    )?;
    push_number(
        &mut out,
        i64::try_from(blocks).map_err(|_| "too many entries for one file")?,
        6,
    )?;
    push_number(&mut out, file.entries, 8)?;
    push_number(&mut out, file.hash % 10_000_000_000, 10)?;
    push_number(&mut out, file.debits, 12)?;
    push_number(&mut out, file.credits, 12)?;
    push_left(&mut out, "", 39);
    end_record(&mut out, start)?;

    // ---- padding ----
    for _ in records..blocks * BLOCKING_FACTOR {
        out.extend(std::iter::repeat_n('9', RECORD_LEN));
        out.push('\n');
    }
    Ok(out)
}

/// One side of an instruction, as an entry.
struct Entry<'a> {
    sec: Sec,
    is_debit: bool,
    amount_minor: i64,
    instruction_id: i64,
    /// The debtor's name: what a CIE entry carries as its individual name.
    payer: &'a str,
    trace: i64,
}

/// Write one entry detail record. Returns the 8-digit receiving bank id, for the entry
/// hash.
fn entry(out: &mut String, p: &OpenedParty, e: &Entry<'_>, odfi8: &str) -> Result<i64, String> {
    let details = &p.party.details;
    let routing = details
        .routing_number
        .as_deref()
        .filter(|r| r.len() == 9)
        .ok_or_else(|| format!("{} has no routing number", p.party.account_ref))?;
    let code = match (details.account_type, e.is_debit) {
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
    // The individual ID: on a biller's credit, the customer's number with it; otherwise
    // our instruction.
    let our_id = format!("PI{}", e.instruction_id);
    let id = match (&p.customer_number, e.is_debit) {
        (Some(n), false) => n.expose(),
        _ => our_id.as_str(),
    };
    let id_width = match e.sec {
        Sec::Ppd => 15,
        Sec::Cie => 22,
    };
    if id.len() > id_width {
        return Err(format!(
            "{}'s identification is too long for a {} entry",
            p.party.account_ref,
            e.sec.code()
        ));
    }

    let start = out.len();
    out.push('6');
    out.push_str(code);
    out.push_str(&routing[..8]); // receiving bank
    out.push_str(&routing[8..]); // its check digit
    push_left(out, number, 17);
    push_number(out, e.amount_minor, 10)?;
    match e.sec {
        Sec::Ppd => {
            push_left(out, id, 15);
            push_left(out, &bank_text(&p.party.name, ""), 22);
        }
        Sec::Cie => {
            push_left(out, &bank_text(e.payer, ""), 15);
            push_left(out, id, 22);
        }
    }
    push_left(out, "", 2); // discretionary data
    out.push('0'); // no addenda
    out.push_str(odfi8);
    push_number(out, e.trace, 7)?;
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
    fn bill_payments_are_a_cie_batch_with_the_customer_number() {
        use common::{accounts::AccountKind, sensitive::Sensitive};
        let mut biller = us(
            "BIL-00001009",
            "Harbor Credit Card",
            "021000021",
            "555000111",
            Checking,
        );
        biller.party.kind = AccountKind::Biller;
        // A card issuer: the customer's number is the card number, 16 digits.
        biller.customer_number = Some(Sensitive::new("4242424242424242"));
        let jane = || {
            us(
                "ACC-00001001",
                "Jane Doe",
                "091000019",
                "1234567890",
                Checking,
            )
        };
        let acme = us(
            "ACC-00001002",
            "Acme Supplies Inc",
            "011000015",
            "5550001",
            Savings,
        );
        let items = vec![
            item(9, Rail::Ach, 4_200, "USD", "bill", jane(), biller),
            item(10, Rail::Ach, 100, "USD", "", jane(), acme),
        ];
        let f = build(9, &items, &originator(), now()).unwrap();
        let lines: Vec<&str> = f.lines().collect();
        // 1; 5 PPD: the bill's debit, the payment's debit and credit; 8;
        // 5 CIE: the biller's credit; 8; 9. Exactly one block.
        assert_eq!(lines.len(), 10);
        assert_eq!(&lines[1][..4], "5200");
        assert_eq!(&lines[1][50..53], "PPD");
        assert_eq!(&lines[1][87..94], "0000001");
        assert_eq!(&lines[2][1..3], "27", "the payer's debit, in the PPD batch");
        assert_eq!(&lines[2][39..54], "PI9            ");
        assert_eq!(&lines[2][54..76], "JANE DOE              ");
        assert_eq!(&lines[3][39..54], "PI10           ", "the payment");
        assert_eq!(&lines[4][39..54], "PI10           ");
        assert_eq!(&lines[5][..4], "8200");
        assert_eq!(&lines[5][20..32], "000000004300", "PPD debits: both");
        assert_eq!(
            &lines[5][32..44],
            "000000000100",
            "PPD credits: the payment"
        );
        assert_eq!(&lines[6][..4], "5220", "CIE: credits only");
        assert_eq!(
            &lines[6][50..63],
            "CIEBILL PAY  ",
            "bill payments: their own CIE batch"
        );
        assert_eq!(&lines[6][87..94], "0000002", "batch number 2");
        assert_eq!(
            lines[7],
            "622021000021555000111        0000004200JANE DOE       4242424242424242        0091000010000004",
            "the biller's credit: the payer's name, then the card number in full"
        );
        assert_eq!(&lines[8][..4], "8220");
        assert_eq!(&lines[8][4..10], "000001");
        assert_eq!(&lines[8][20..32], "000000000000", "no CIE debits");
        assert_eq!(&lines[8][32..44], "000000004200");
        assert_eq!(&lines[8][87..94], "0000002");
        assert_eq!(&lines[9][1..7], "000002", "two batches in the file");
        assert_eq!(&lines[9][13..21], "00000004", "four entries");
        assert_eq!(&lines[9][31..43], "000000004300", "debits");
        assert_eq!(
            &lines[9][43..55],
            "000000004300",
            "credits: the file balances"
        );
    }

    #[test]
    fn an_id_too_long_for_its_entry_is_refused() {
        use common::sensitive::Sensitive;
        let mut biller = us("BIL-1", "B", "021000021", "555000111", Checking);
        biller.customer_number = Some(Sensitive::new("A".repeat(23)));
        let items = vec![item(
            1,
            Rail::Ach,
            100,
            "USD",
            "",
            us("ACC-1", "A", "021000021", "123456789", Checking),
            biller,
        )];
        assert!(build(7, &items, &originator(), now()).is_err());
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
