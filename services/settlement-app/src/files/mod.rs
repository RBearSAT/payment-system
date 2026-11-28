//! Transaction files, one format per rail:
//!
//! | Rail | File | Module |
//! |------|------|--------|
//! | ACH  | NACHA (94-character records) | [`nacha`] |
//! | Bacs | Bacs Standard 18 (100-character records, simplified labels) | [`bacs`] |
//! | SEPA | ISO 20022 `pain.001.001.09` credit transfers (XML) | [`sepa`] |
//! | Card | Card batch (CSV) | [`card`] |
//! | Wire | ISO 20022 `pain.001.001.09`, cross-border (XML) | [`wire`] |
//! | Check | Check file (CSV): checks to print and mail | [`check`] |
//!
//! The builders get each party's number already opened ([`OpenedItem`]) and write
//! straight into one [`Zeroizing`] buffer, so the plain text only exists in the
//! [`Sensitive`] values and that buffer, and both are wiped from memory afterwards.
//!
//! The Bank's own accounts (ACC-) appear as themselves in ACH and card files (their
//! numbers are at this Bank). Bacs, SEPA and wire files go to the correspondent bank,
//! and are paid from the Bank's nostro account there in the payee's currency
//! ([`own_account`]): that's who the payee's bank sees paying. The customer's own
//! account was debited in dollars at the quoted rate; its number isn't in the file.

pub mod bacs;
pub mod card;
pub mod check;
pub mod nacha;
pub mod sepa;
pub mod wire;

use chrono::{DateTime, Datelike, NaiveDate, Utc, Weekday};
use common::{
    accounts::{AccountDetails, AccountKind, ForeignScheme},
    instructions::{Instruction, Rail},
    sensitive::Sensitive,
    settlement::SettlementParty,
};
use zeroize::Zeroizing;

/// One side of an instruction with its number opened.
pub struct OpenedParty {
    pub party: SettlementParty,
    pub number: Sensitive,
    /// A biller's: the customer's account number with it.
    pub customer_number: Option<Sensitive>,
}

pub struct OpenedItem {
    pub instruction: Instruction,
    pub debtor: OpenedParty,
    pub creditor: OpenedParty,
}

/// Who is sending the files: our own details at each scheme. Read from the environment
/// (see `main.rs`); the defaults are test values.
#[derive(Debug, Clone)]
pub struct Originator {
    /// Company / initiating party name.
    pub name: String,
    /// ACH: the originating bank's (ODFI's) routing number; the file goes to it.
    pub ach_odfi_routing: String,
    pub ach_odfi_name: String,
    /// ACH: our 10-character company identification.
    pub ach_company_id: String,
    /// Bacs: the correspondent's 6-digit Service User Number, which it sends our files under.
    pub bacs_sun: String,
    /// Bacs: our GBP nostro at the correspondent, which pays UK accounts and takes the
    /// contra record that balances the file.
    pub bacs_sort_code: String,
    pub bacs_account: String,
    /// SEPA: our EUR nostro at the correspondent.
    pub sepa_iban: String,
    /// The correspondent's BIC: the debtor's bank in every pain.001 we send it.
    pub correspondent_bic: String,
    /// Wires: our nostro at the correspondent in each other currency is `{nostro_id}-{CCY}`.
    pub nostro_id: String,
}

/// The Bank's nostro account that pays on `rail` in `currency`: the debtor side of a
/// payment abroad from one of its customers' (ACC-) accounts. `None` on other rails.
pub fn own_account(rail: Rail, o: &Originator, currency: &str) -> Option<OpenedParty> {
    let (details, number, label) = match rail {
        Rail::Bacs => (
            AccountDetails {
                scheme: Some(ForeignScheme::Bacs),
                sort_code: Some(o.bacs_sort_code.clone()),
                ..Default::default()
            },
            o.bacs_account.clone(),
            "the Bank's GBP nostro".to_string(),
        ),
        Rail::Sepa => (
            AccountDetails {
                scheme: Some(ForeignScheme::Sepa),
                bic: Some(o.correspondent_bic.clone()),
                country: o.sepa_iban.get(..2).map(str::to_string),
                ..Default::default()
            },
            o.sepa_iban.clone(),
            "the Bank's EUR nostro".to_string(),
        ),
        Rail::Wire => (
            AccountDetails {
                scheme: Some(ForeignScheme::Wire),
                bic: Some(o.correspondent_bic.clone()),
                ..Default::default()
            },
            format!("{}-{currency}", o.nostro_id),
            format!("the Bank's {currency} nostro"),
        ),
        Rail::Book | Rail::Ach | Rail::Card | Rail::Check => return None,
    };
    Some(OpenedParty {
        party: SettlementParty {
            account_ref: label,
            name: o.name.clone(),
            kind: AccountKind::ForeignBank,
            details: AccountDetails {
                number_masked: common::sensitive::mask(&number),
                ..details
            },
            number_sealed: String::new(),
            sealed_ref: String::new(),
            customer_number_sealed: None,
            payee: None,
        },
        number: Sensitive::new(number),
        customer_number: None,
    })
}

/// A finished file: its name in the outbox and its contents.
pub struct File {
    pub name: String,
    pub contents: Zeroizing<String>,
}

/// Build the file for a batch.
pub fn build(
    rail: Rail,
    batch_id: i64,
    items: &[OpenedItem],
    originator: &Originator,
    now: DateTime<Utc>,
) -> Result<File, String> {
    if items.is_empty() {
        return Err("a batch needs at least one instruction".into());
    }
    if let Some(i) = items.iter().find(|i| i.instruction.rail != rail) {
        return Err(format!(
            "instruction {} is on the {} rail, not {rail}",
            i.instruction.id, i.instruction.rail
        ));
    }
    let contents = match rail {
        Rail::Book => return Err("book transfers have no file".into()),
        Rail::Ach => nacha::build(batch_id, items, originator, now)?,
        Rail::Bacs => bacs::build(batch_id, items, originator, now)?,
        Rail::Sepa => sepa::build(batch_id, items, originator, now)?,
        Rail::Card => card::build(batch_id, items)?,
        Rail::Wire => wire::build(batch_id, items, originator, now)?,
        Rail::Check => check::build(batch_id, items, now)?,
    };
    let extension = match rail {
        Rail::Book => "",
        Rail::Ach => "ach",
        Rail::Bacs => "txt",
        Rail::Sepa => "xml",
        Rail::Card => "csv",
        Rail::Wire => "xml",
        Rail::Check => "csv",
    };
    Ok(File {
        name: format!(
            "{rail}-{batch_id:06}-{}.{extension}",
            now.format("%Y%m%dT%H%M%S")
        ),
        contents,
    })
}

/// The next business day after `day` (weekends skipped; bank holidays aren't known).
pub fn next_business_day(day: NaiveDate) -> NaiveDate {
    day.iter_days()
        .skip(1)
        .find(|d| !matches!(d.weekday(), Weekday::Sat | Weekday::Sun))
        // Only at the end of the calendar (year 262143): stay on the day.
        .unwrap_or(day)
}

/// Names and references for fixed-width bank formats: transliterated to ASCII
/// ("Müller" → "MULLER"), uppercased, and limited to letters, digits, spaces and
/// `allowed` punctuation.
pub fn bank_text(s: &str, allowed: &str) -> String {
    deunicode::deunicode(s)
        .to_ascii_uppercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == ' ' || allowed.contains(c) {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Append `value` left-justified in a field of `width`: cut if too long, space-padded.
pub fn push_left(out: &mut String, value: &str, width: usize) {
    let mut n = 0;
    for c in value.chars().take(width) {
        out.push(c);
        n += 1;
    }
    out.extend(std::iter::repeat_n(' ', width - n));
}

/// Append a number right-justified and zero-padded in a field of `width`. Fails if it
/// doesn't fit (it's never cut).
pub fn push_number(out: &mut String, value: i64, width: usize) -> Result<(), String> {
    let digits = value.to_string();
    if value < 0 || digits.len() > width {
        return Err(format!("{value} doesn't fit in a {width}-digit field"));
    }
    out.extend(std::iter::repeat_n('0', width - digits.len()));
    out.push_str(&digits);
    Ok(())
}

/// Append a string of digits right-justified and zero-padded in a field of `width`.
pub fn push_digits(out: &mut String, digits: &str, width: usize) -> Result<(), String> {
    if digits.len() > width || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "a {width}-digit field got a value that doesn't fit"
        ));
    }
    out.extend(std::iter::repeat_n('0', width - digits.len()));
    out.push_str(digits);
    Ok(())
}

/// Minor units as a decimal with 2 places: 12345 → "123.45".
pub fn decimal_2(minor: i64) -> String {
    format!("{}.{:02}", minor / 100, minor % 100)
}

/// Minor units in `currency`'s own decimals: 12345 USD → "123.45", 15000 JPY → "15000".
pub fn decimal(minor: i64, currency: &str) -> rust_decimal::Decimal {
    rust_decimal::Decimal::new(minor, common::money::decimals(currency))
}

#[cfg(test)]
pub(crate) mod test_data {
    //! Instructions and parties for the format tests.

    use chrono::{TimeZone, Utc};
    use common::{
        account_rules::CardBrand,
        accounts::{AccountDetails, AccountKind, UsAccountType},
        instructions::{Instruction, InstructionKind, InstructionStatus, Rail},
        sensitive::Sensitive,
        settlement::SettlementParty,
    };

    use super::{OpenedItem, OpenedParty, Originator};

    pub fn now() -> chrono::DateTime<Utc> {
        // A Thursday, so the next business day is Friday the 27th.
        Utc.with_ymd_and_hms(2026, 11, 26, 10, 15, 0).unwrap()
    }

    pub fn originator() -> Originator {
        Originator {
            name: "Payment System Test".into(),
            ach_odfi_routing: "091000019".into(),
            ach_odfi_name: "Test Bank".into(),
            ach_company_id: "1234567890".into(),
            bacs_sun: "123456".into(),
            bacs_sort_code: "400000".into(),
            bacs_account: "12345678".into(),
            sepa_iban: "DE02120300000000202051".into(),
            correspondent_bic: "MOCKUS33XXX".into(),
            nostro_id: "PST-NOSTRO".into(),
        }
    }

    pub fn party(
        account_ref: &str,
        name: &str,
        kind: AccountKind,
        details: AccountDetails,
        number: &str,
    ) -> OpenedParty {
        OpenedParty {
            party: SettlementParty {
                account_ref: account_ref.into(),
                name: name.into(),
                kind,
                details: AccountDetails {
                    number_masked: common::sensitive::mask(number),
                    ..details
                },
                number_sealed: String::new(),
                sealed_ref: account_ref.into(),
                customer_number_sealed: None,
                payee: None,
            },
            number: Sensitive::new(number),
            customer_number: None,
        }
    }

    pub fn us(
        account_ref: &str,
        name: &str,
        routing: &str,
        number: &str,
        t: UsAccountType,
    ) -> OpenedParty {
        party(
            account_ref,
            name,
            AccountKind::UsBank,
            AccountDetails {
                routing_number: Some(routing.into()),
                account_type: Some(t),
                ..Default::default()
            },
            number,
        )
    }

    pub fn uk(account_ref: &str, name: &str, sort: &str, number: &str) -> OpenedParty {
        party(
            account_ref,
            name,
            AccountKind::ForeignBank,
            AccountDetails {
                scheme: Some(common::accounts::ForeignScheme::Bacs),
                sort_code: Some(sort.into()),
                ..Default::default()
            },
            number,
        )
    }

    pub fn eu(account_ref: &str, name: &str, iban: &str, bic: Option<&str>) -> OpenedParty {
        party(
            account_ref,
            name,
            AccountKind::ForeignBank,
            AccountDetails {
                scheme: Some(common::accounts::ForeignScheme::Sepa),
                bic: bic.map(str::to_string),
                country: Some(iban[..2].into()),
                ..Default::default()
            },
            iban,
        )
    }

    pub fn card(account_ref: &str, name: &str, pan: &str) -> OpenedParty {
        party(
            account_ref,
            name,
            AccountKind::Card,
            AccountDetails {
                card_brand: Some(CardBrand::Visa),
                card_exp_month: Some(12),
                card_exp_year: Some(2030),
                ..Default::default()
            },
            pan,
        )
    }

    pub fn item(
        id: i64,
        rail: Rail,
        amount_minor: i64,
        currency: &str,
        reference: &str,
        debtor: OpenedParty,
        creditor: OpenedParty,
    ) -> OpenedItem {
        OpenedItem {
            instruction: Instruction {
                id,
                kind: InstructionKind::Transfer,
                status: InstructionStatus::Submitted,
                amount_minor,
                currency: currency.into(),
                debtor_account: debtor.party.account_ref.clone(),
                creditor_account: creditor.party.account_ref.clone(),
                reference: reference.into(),
                rail,
                batch_id: Some(7),
                fx: None,
                failure_reason: None,
                submitted_by: "alice".into(),
                paid_into: None,
                created_at: now(),
                updated_at: now(),
            },
            debtor,
            creditor,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields() {
        let mut s = String::new();
        push_left(&mut s, "ABC", 5);
        push_number(&mut s, 42, 4).unwrap();
        push_digits(&mut s, "123", 5).unwrap();
        assert_eq!(s, "ABC  004200123");
        let mut s = String::new();
        push_left(&mut s, "TOO LONG", 3);
        assert_eq!(s, "TOO");
        assert!(push_number(&mut s, 12345, 4).is_err(), "never cut a number");
        assert!(push_digits(&mut s, "12a", 4).is_err());
    }

    #[test]
    fn bank_text_is_plain_uppercase_ascii() {
        assert_eq!(
            bank_text("Jürgen  Müller-Lüdenscheidt", "-"),
            "JURGEN MULLER-LUDENSCHEIDT"
        );
        assert_eq!(bank_text("O'Brien & Co.", ""), "O BRIEN CO");
        assert_eq!(bank_text("Zoë/Ålesund", "/"), "ZOE/ALESUND");
    }

    #[test]
    fn business_days() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        assert_eq!(next_business_day(d(11, 26)), d(11, 27)); // Thu → Fri
        assert_eq!(next_business_day(d(11, 27)), d(11, 30)); // Fri → Mon
        assert_eq!(next_business_day(d(11, 28)), d(11, 30)); // Sat → Mon
    }

    #[test]
    fn decimals() {
        assert_eq!(decimal_2(12_345), "123.45");
        assert_eq!(decimal_2(5), "0.05");
        assert_eq!(decimal_2(100), "1.00");
    }

    #[test]
    fn refuses_mixed_rails_and_names_files() {
        use common::accounts::UsAccountType;
        use test_data::*;
        let items = vec![item(
            1,
            Rail::Ach,
            100,
            "USD",
            "",
            us(
                "ACC-1",
                "A",
                "021000021",
                "123456789",
                UsAccountType::Checking,
            ),
            us(
                "ACC-2",
                "B",
                "021000021",
                "987654321",
                UsAccountType::Savings,
            ),
        )];
        assert!(build(Rail::Sepa, 7, &items, &originator(), now()).is_err());
        let f = build(Rail::Ach, 7, &items, &originator(), now()).unwrap();
        assert_eq!(f.name, "ach-000007-20261126T101500.ach");
    }
}
