//! Bacs Standard 18 files (UK).
//!
//! The data records follow the Standard 18 layout (100 characters each). The header and
//! trailer labels (VOL1, HDR1, UHL1, EOF1, UTL1) are a simplified version that carries
//! the same information: who we are, the processing day, and the control totals. Before
//! sending to a real bureau, check them against its specification.
//!
//! Each instruction becomes a direct debit (code 17) from the debtor and a credit
//! (code 99) to the creditor, plus two contra records against our own account that
//! balance them, as Standard 18 requires.
//!
//! Data record:
//!
//! | Pos.   | Len | Field                                   |
//! |--------|-----|-----------------------------------------|
//! | 1–6    | 6   | destination sort code                   |
//! | 7–14   | 8   | destination account number              |
//! | 15     | 1   | destination account type (0)            |
//! | 16–17  | 2   | transaction code (17 debit, 99 credit)  |
//! | 18–23  | 6   | originating sort code                   |
//! | 24–31  | 8   | originating account number              |
//! | 32–35  | 4   | free format (blank)                     |
//! | 36–46  | 11  | amount in pence                         |
//! | 47–64  | 18  | service user's name                     |
//! | 65–82  | 18  | service user's reference                |
//! | 83–100 | 18  | destination account name                |

use chrono::{DateTime, Datelike, Utc};
use zeroize::Zeroizing;

use super::{
    OpenedItem, Originator, bank_text, next_business_day, push_digits, push_left, push_number,
};

const RECORD_LEN: usize = 100;
const LABEL_LEN: usize = 80;
/// Characters Bacs allows besides letters, digits and spaces.
const BACS_PUNCTUATION: &str = ".&/-";

pub fn build(
    batch_id: i64,
    items: &[OpenedItem],
    o: &Originator,
    now: DateTime<Utc>,
) -> Result<Zeroizing<String>, String> {
    let mut out = Zeroizing::new(String::with_capacity(
        (items.len() * 2 + 2) * (RECORD_LEN + 1) + 6 * (LABEL_LEN + 1),
    ));
    let processing = next_business_day(now.date_naive());
    // Bacs dates are " yyddd" (Julian day of the year).
    let julian = format!(" {:02}{:03}", processing.year() % 100, processing.ordinal());
    let user_name = bank_text(&o.name, BACS_PUNCTUATION);
    let serial = format!("{:06}", batch_id % 1_000_000);

    // ---- Labels ----
    label(&mut out, &format!("VOL1{serial} {:<20}{}", "", o.bacs_sun))?;
    label(
        &mut out,
        &format!(
            "HDR1A{}S  1{}{serial}00010001       {julian}",
            o.bacs_sun, o.bacs_sun
        ),
    )?;
    label(
        &mut out,
        &format!("UHL1{julian}999999    000000001 DAILY  001"),
    )?;

    // ---- Data records ----
    let (mut debits, mut credits) = (0i64, 0i64);
    let mut count = 0i64;
    for item in items {
        let i = &item.instruction;
        if i.currency != "GBP" {
            return Err(format!("instruction {} isn't in GBP", i.id));
        }
        let reference = bank_text(&format!("PI{} {}", i.id, i.reference), BACS_PUNCTUATION);
        for (party, code) in [(&item.debtor, "17"), (&item.creditor, "99")] {
            let sort = party
                .party
                .details
                .sort_code
                .as_deref()
                .ok_or_else(|| format!("{} has no sort code", party.party.account_ref))?;
            record(
                &mut out,
                sort,
                party.number.expose(),
                code,
                o,
                i.amount_minor,
                &user_name,
                &reference,
                &bank_text(&party.party.name, BACS_PUNCTUATION),
            )?;
            count += 1;
            if code == "17" {
                debits += i.amount_minor;
            } else {
                credits += i.amount_minor;
            }
        }
    }

    // ---- Contras: our own account takes the other side of each total ----
    // Money collected by the debits is credited to us (99); money paid out by the
    // credits is debited from us (17).
    record(
        &mut out,
        &o.bacs_sort_code,
        &o.bacs_account,
        "99",
        o,
        debits,
        &user_name,
        "CONTRA",
        &user_name,
    )?;
    record(
        &mut out,
        &o.bacs_sort_code,
        &o.bacs_account,
        "17",
        o,
        credits,
        &user_name,
        "CONTRA",
        &user_name,
    )?;
    let total_debits = debits + credits;
    let total_credits = credits + debits;
    let (debit_count, credit_count) = (count / 2 + 1, count / 2 + 1);

    // ---- Trailer labels ----
    label(
        &mut out,
        &format!(
            "EOF1A{}S  1{}{serial}00010001       {julian}",
            o.bacs_sun, o.bacs_sun
        ),
    )?;
    let mut utl = String::from("UTL1");
    push_number(&mut utl, total_debits, 13)?;
    push_number(&mut utl, total_credits, 13)?;
    push_number(&mut utl, debit_count, 7)?;
    push_number(&mut utl, credit_count, 7)?;
    label(&mut out, &utl)?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn record(
    out: &mut String,
    sort_code: &str,
    account: &str,
    code: &str,
    o: &Originator,
    amount_minor: i64,
    user_name: &str,
    reference: &str,
    account_name: &str,
) -> Result<(), String> {
    if account.len() != 8 {
        return Err("a Bacs account number must be 8 digits".into());
    }
    let start = out.len();
    push_digits(out, sort_code, 6)?;
    push_digits(out, account, 8)?;
    out.push('0');
    out.push_str(code);
    push_digits(out, &o.bacs_sort_code, 6)?;
    push_digits(out, &o.bacs_account, 8)?;
    push_left(out, "", 4);
    push_number(out, amount_minor, 11)?;
    push_left(out, user_name, 18);
    push_left(out, reference, 18);
    push_left(out, account_name, 18);
    let len = out.len() - start;
    if len != RECORD_LEN {
        return Err(format!(
            "internal error: a Bacs record came out {len} characters long"
        ));
    }
    out.push('\n');
    Ok(())
}

/// A header/trailer label, space-padded to 80 characters.
fn label(out: &mut String, text: &str) -> Result<(), String> {
    if text.len() > LABEL_LEN {
        return Err("internal error: a Bacs label is too long".into());
    }
    push_left(out, text, LABEL_LEN);
    out.push('\n');
    Ok(())
}

#[cfg(test)]
mod tests {
    use common::instructions::Rail;

    use super::*;
    use crate::files::test_data::*;

    fn file() -> Zeroizing<String> {
        let items = vec![item(
            51,
            Rail::Bacs,
            250_000,
            "GBP",
            "Rent Dec",
            uk("ACC-00001003", "Sam Smith", "123456", "31415926"),
            uk("ACC-00001004", "Flat Lettings Ltd", "200000", "27182818"),
        )];
        build(7, &items, &originator(), now()).unwrap()
    }

    #[test]
    fn layout() {
        let f = file();
        let lines: Vec<&str> = f.lines().collect();
        assert_eq!(
            lines.len(),
            3 + 2 + 2 + 2,
            "labels, 2 records, 2 contras, trailers"
        );
        for l in &lines[..3] {
            assert_eq!(l.len(), 80);
        }
        for l in &lines[3..7] {
            assert_eq!(l.len(), 100, "{l:?}");
        }
        assert!(lines[0].starts_with("VOL1000007"));
        assert!(lines[2].starts_with("UHL1 26331"), "{}", lines[2]); // processing day 27 Nov 2026
    }

    #[test]
    fn data_records() {
        let f = file();
        let lines: Vec<&str> = f.lines().collect();
        let debit = lines[3];
        assert_eq!(&debit[0..6], "123456");
        assert_eq!(&debit[6..14], "31415926");
        assert_eq!(&debit[14..15], "0");
        assert_eq!(&debit[15..17], "17");
        assert_eq!(&debit[17..23], "400000");
        assert_eq!(&debit[23..31], "12345678");
        assert_eq!(&debit[35..46], "00000250000");
        assert_eq!(debit[46..64].trim_end(), "PAYMENT SYSTEM TES");
        assert_eq!(debit[64..82].trim_end(), "PI51 RENT DEC");
        assert_eq!(debit[82..100].trim_end(), "SAM SMITH");
        let credit = lines[4];
        assert_eq!(&credit[0..14], "20000027182818");
        assert_eq!(&credit[15..17], "99");
        // Contras against our own account.
        assert_eq!(&lines[5][0..17], "40000012345678099");
        assert_eq!(&lines[6][0..17], "40000012345678017");
        assert_eq!(lines[5][64..82].trim_end(), "CONTRA");
    }

    #[test]
    fn trailer_totals_balance() {
        let f = file();
        let utl = f.lines().last().unwrap();
        assert_eq!(&utl[0..4], "UTL1");
        assert_eq!(&utl[4..17], "0000000500000", "debits incl. contra");
        assert_eq!(&utl[17..30], "0000000500000", "credits incl. contra");
        assert_eq!(&utl[30..37], "0000002");
        assert_eq!(&utl[37..44], "0000002");
    }
}
