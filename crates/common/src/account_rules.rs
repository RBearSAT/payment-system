//! Checks for bank codes, account numbers, IBANs and card numbers.
//!
//! Error messages describe what's wrong but never repeat the value, so they're safe to
//! show and log even when the value is sensitive.

use chrono::{Datelike, NaiveDate};

use crate::sensitive::Sensitive;

/// A US ABA routing number: 9 digits whose weighted sum (3, 7, 1, repeating) is a
/// multiple of 10. Spaces are ignored. Returns the 9 digits.
pub fn routing_number(input: &str) -> Result<String, String> {
    let digits: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.len() != 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("routing number must be 9 digits".into());
    }
    let sum: u32 = digits
        .bytes()
        .zip([3, 7, 1].iter().cycle())
        .map(|(b, w)| u32::from(b - b'0') * w)
        .sum();
    if !sum.is_multiple_of(10) {
        return Err("routing number isn't valid (its check digit doesn't match)".into());
    }
    Ok(digits)
}

/// A US bank account number: 4 to 17 digits (spaces and dashes are ignored).
pub fn us_account_number(input: &Sensitive) -> Result<Sensitive, String> {
    let n = input.compact();
    if !(4..=17).contains(&n.expose().len()) || !all_digits(n.expose()) {
        return Err("account number must be 4 to 17 digits".into());
    }
    Ok(n)
}

/// A UK sort code: 6 digits, typed as "12-34-56", "12 34 56" or "123456". Returns the 6
/// digits.
pub fn sort_code(input: &str) -> Result<String, String> {
    let digits: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if digits.len() != 6 || !all_digits(&digits) {
        return Err("sort code must be 6 digits, e.g. 12-34-56".into());
    }
    Ok(digits)
}

/// A sort code for display: "123456" → "12-34-56".
pub fn format_sort_code(digits: &str) -> String {
    if digits.len() == 6 {
        format!("{}-{}-{}", &digits[0..2], &digits[2..4], &digits[4..6])
    } else {
        digits.to_string()
    }
}

/// A UK bank account number: 8 digits (spaces and dashes are ignored).
pub fn uk_account_number(input: &Sensitive) -> Result<Sensitive, String> {
    let n = input.compact();
    if n.expose().len() != 8 || !all_digits(n.expose()) {
        return Err("UK account number must be 8 digits".into());
    }
    Ok(n)
}

/// IBAN lengths for the SEPA countries the EU bank kind accepts. (The UK is part of SEPA
/// too, but UK accounts are their own kind, with sort codes.)
const SEPA_IBAN_LENGTHS: &[(&str, usize)] = &[
    ("AD", 24),
    ("AT", 20),
    ("BE", 16),
    ("BG", 22),
    ("CH", 21),
    ("CY", 28),
    ("CZ", 24),
    ("DE", 22),
    ("DK", 18),
    ("EE", 20),
    ("ES", 24),
    ("FI", 18),
    ("FR", 27),
    ("GI", 23),
    ("GR", 27),
    ("HR", 21),
    ("HU", 28),
    ("IE", 22),
    ("IS", 26),
    ("IT", 27),
    ("LI", 21),
    ("LT", 20),
    ("LU", 20),
    ("LV", 21),
    ("MC", 27),
    ("MT", 31),
    ("NL", 18),
    ("NO", 15),
    ("PL", 28),
    ("PT", 25),
    ("RO", 24),
    ("SE", 24),
    ("SI", 19),
    ("SK", 24),
    ("SM", 27),
    ("VA", 22),
];

/// An IBAN from a SEPA country: the right length for its country and a valid mod-97
/// check. Spaces are ignored and letters uppercased. Returns the compact IBAN and its
/// country code.
pub fn iban(input: &Sensitive) -> Result<(Sensitive, String), String> {
    let iban = input.compact();
    let s = iban.expose();
    if s.len() < 5 {
        return Err("IBAN is too short".into());
    }
    let country = &s[0..2];
    if !country.bytes().all(|b| b.is_ascii_uppercase()) || !all_digits(&s[2..4]) {
        return Err("IBAN must start with a 2-letter country code and 2 check digits".into());
    }
    let Some(&(_, expected)) = SEPA_IBAN_LENGTHS.iter().find(|(c, _)| *c == country) else {
        return Err(format!(
            "IBANs from {country} aren't accepted (SEPA countries only; UK accounts use sort codes)"
        ));
    };
    if s.len() != expected {
        return Err(format!("{country} IBANs are {expected} characters long"));
    }
    if mod97(s) != 1 {
        return Err("IBAN isn't valid (its check digits don't match)".into());
    }
    let country = country.to_string();
    Ok((iban, country))
}

/// The ISO 7064 mod-97 of an IBAN: move the first 4 characters to the end, turn letters
/// into numbers (A = 10 … Z = 35), and take the remainder. A valid IBAN gives 1.
fn mod97(iban: &str) -> u32 {
    let rearranged = iban[4..].bytes().chain(iban[..4].bytes());
    let mut rem: u32 = 0;
    for b in rearranged {
        let value = match b {
            b'0'..=b'9' => u32::from(b - b'0'),
            b'A'..=b'Z' => u32::from(b - b'A') + 10,
            _ => return 0,
        };
        // Letters are two digits long.
        rem = if value >= 10 {
            (rem * 100 + value) % 97
        } else {
            (rem * 10 + value) % 97
        };
    }
    rem
}

/// A BIC (SWIFT code): 4-letter bank, 2-letter country, 2-character location and an
/// optional 3-character branch. Empty is allowed (SEPA doesn't require one). Returns it
/// uppercased, or `None` when empty.
pub fn bic(input: &str) -> Result<Option<String>, String> {
    let b: String = input
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if b.is_empty() {
        return Ok(None);
    }
    let bytes = b.as_bytes();
    let ok = matches!(b.len(), 8 | 11)
        && bytes[..6].iter().all(u8::is_ascii_uppercase)
        && bytes[6..].iter().all(u8::is_ascii_alphanumeric);
    if !ok {
        return Err("BIC must be 8 or 11 characters, e.g. DEUTDEFF or DEUTDEFF500".into());
    }
    Ok(Some(b))
}

/// An account number at a bank outside the UK and SEPA, paid by wire: 4 to 34 letters
/// and digits (spaces and dashes are ignored), uppercased.
pub fn foreign_account_number(input: &Sensitive) -> Result<Sensitive, String> {
    let n = Sensitive::new(
        input
            .compact()
            .expose()
            .replace('-', "")
            .to_ascii_uppercase(),
    );
    let s = n.expose();
    if !(4..=34).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err("account number must be 4 to 34 letters and digits".into());
    }
    Ok(n)
}

/// A country code for a wire: two letters, not the US (that's ACH), the UK (Bacs) or a
/// SEPA country (SEPA). Returns it uppercased.
pub fn wire_country(input: &str) -> Result<String, String> {
    let c = input.trim().to_ascii_uppercase();
    if c.len() != 2 || !c.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err("country must be a 2-letter code, e.g. JP".into());
    }
    if c == "US" {
        return Err("US accounts are paid by ACH: open a US bank account instead".into());
    }
    if c == "GB" {
        return Err("UK accounts are paid by Bacs: open a UK bank account instead".into());
    }
    if SEPA_IBAN_LENGTHS.iter().any(|(sepa, _)| *sepa == c) {
        return Err(format!(
            "{c} is a SEPA country: open an EU bank account (with its IBAN) instead"
        ));
    }
    Ok(c)
}

/// A wire needs the beneficiary bank's BIC, in the account's country.
pub fn wire_bic(input: &str, country: &str) -> Result<String, String> {
    let b = bic(input)?.ok_or("a wire needs the bank's BIC (SWIFT code)")?;
    if &b[4..6] != country {
        return Err(format!(
            "that BIC is for a bank in {}, not {country}",
            &b[4..6]
        ));
    }
    Ok(b)
}

/// Card networks, from the number's leading digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardBrand {
    Visa,
    Mastercard,
    Amex,
    Discover,
    /// The Bank's own network: the cards it issues (see `bank_identity`).
    Bank,
}

impl CardBrand {
    pub const ALL: [Self; 5] = [
        Self::Visa,
        Self::Mastercard,
        Self::Amex,
        Self::Discover,
        Self::Bank,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Visa => "visa",
            Self::Mastercard => "mastercard",
            Self::Amex => "amex",
            Self::Discover => "discover",
            Self::Bank => "bank",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Visa => "Visa",
            Self::Mastercard => "Mastercard",
            Self::Amex => "American Express",
            Self::Discover => "Discover",
            Self::Bank => "Bank card",
        }
    }

    fn detect(pan: &str) -> Option<Self> {
        let prefix = |n: usize| pan.get(..n).and_then(|p| p.parse::<u32>().ok());
        match (prefix(1), prefix(2), prefix(3), prefix(4)) {
            (_, Some(34 | 37), _, _) => Some(Self::Amex),
            (Some(4), _, _, _) => Some(Self::Visa),
            (_, Some(51..=55), _, _) | (_, _, _, Some(2221..=2720)) => Some(Self::Mastercard),
            (_, _, _, Some(6011)) | (_, Some(65), _, _) | (_, _, Some(644..=649), _) => {
                Some(Self::Discover)
            }
            _ => None,
        }
    }
}

string_enum!(CardBrand, "card brand");

/// The published test card numbers this system accepts. This is a test system: any
/// other number, even a valid one, is refused, so a real card can't get in by accident.
pub const TEST_CARDS: &[&str] = &[
    "4242424242424242",
    "4111111111111111",
    "4012888888881881",
    "4000056655665556",
    "5555555555554444",
    "5105105105105100",
    "2223003122003222",
    "5200828282828210",
    "378282246310005",
    "371449635398431",
    "6011111111111117",
    "6011000990139424",
];

/// A card number: 12–19 digits passing the Luhn check, on the test-card list, from a
/// known network. Spaces and dashes are ignored.
pub fn card_number(input: &Sensitive) -> Result<(Sensitive, CardBrand), String> {
    let pan = input.compact();
    let s = pan.expose();
    if !(12..=19).contains(&s.len()) || !all_digits(s) {
        return Err("card number must be 12 to 19 digits".into());
    }
    if !luhn(s) {
        return Err("card number isn't valid (its check digit doesn't match)".into());
    }
    if !TEST_CARDS.contains(&s) {
        return Err(
            "only published test card numbers are accepted, e.g. 4242 4242 4242 4242".into(),
        );
    }
    let brand = CardBrand::detect(s).ok_or("card network isn't supported")?;
    Ok((pan, brand))
}

/// Whether a string of digits passes the Luhn (mod 10) check.
pub fn luhn_valid(digits: &str) -> bool {
    all_digits(digits) && luhn(digits)
}

/// The digit that makes `partial` + it pass the Luhn check (for issuing card numbers).
pub fn luhn_check_digit(partial: &str) -> char {
    (b'0'..=b'9')
        .map(char::from)
        .find(|d| luhn(&format!("{partial}{d}")))
        .unwrap_or('0')
}

/// The Luhn (mod 10) check used by card numbers.
fn luhn(digits: &str) -> bool {
    let sum: u32 = digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = u32::from(b - b'0');
            if i % 2 == 1 {
                let d2 = d * 2;
                if d2 > 9 { d2 - 9 } else { d2 }
            } else {
                d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

/// A card expiry: month 1–12 and a 4-digit year, not before `today`'s month.
pub fn card_expiry(month: u8, year: u16, today: NaiveDate) -> Result<(), String> {
    if !(1..=12).contains(&month) {
        return Err("expiry month must be 1 to 12".into());
    }
    if !(2000..=2100).contains(&year) {
        return Err("expiry year must have 4 digits, e.g. 2030".into());
    }
    if card_expired(month, year, today) {
        return Err("card has expired".into());
    }
    Ok(())
}

/// Whether a card expiring at the end of `month`/`year` has expired by `today`.
pub fn card_expired(month: u8, year: u16, today: NaiveDate) -> bool {
    (i32::from(year), u32::from(month)) < (today.year(), today.month())
}

fn all_digits(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Sensitive {
        Sensitive::new(v)
    }

    #[test]
    fn routing_numbers() {
        assert_eq!(routing_number("021000021").unwrap(), "021000021");
        assert_eq!(routing_number(" 011000015 ").unwrap(), "011000015");
        assert!(routing_number("021000022").is_err(), "bad check digit");
        assert!(routing_number("02100002").is_err(), "too short");
        assert!(routing_number("02100002A").is_err());
    }

    #[test]
    fn us_account_numbers() {
        assert_eq!(
            us_account_number(&s("1234-5678 9")).unwrap().expose(),
            "123456789"
        );
        assert!(us_account_number(&s("123")).is_err());
        assert!(us_account_number(&s("123456789012345678")).is_err());
        assert!(us_account_number(&s("12AB5")).is_err());
    }

    #[test]
    fn sort_codes_and_uk_accounts() {
        assert_eq!(sort_code("12-34-56").unwrap(), "123456");
        assert_eq!(sort_code("12 34 56").unwrap(), "123456");
        assert!(sort_code("12345").is_err());
        assert_eq!(format_sort_code("123456"), "12-34-56");
        assert_eq!(
            uk_account_number(&s("3141 5926")).unwrap().expose(),
            "31415926"
        );
        assert!(uk_account_number(&s("1234567")).is_err());
    }

    #[test]
    fn ibans() {
        for (good, country) in [
            ("DE89 3704 0044 0532 0130 00", "DE"),
            ("fr1420041010050500013m02606", "FR"),
            ("NL91ABNA0417164300", "NL"),
            ("BE68539007547034", "BE"),
            ("ES9121000418450200051332", "ES"),
            ("IT60X0542811101000000123456", "IT"),
        ] {
            let (iban, c) = iban(&s(good)).unwrap_or_else(|e| panic!("{good}: {e}"));
            assert_eq!(c, country);
            assert!(!iban.expose().contains(' '));
        }
        assert!(
            iban(&s("DE89370400440532013001")).is_err(),
            "bad check digits"
        );
        assert!(iban(&s("DE8937040044053201300")).is_err(), "wrong length");
        assert!(
            iban(&s("GB82WEST12345698765432")).is_err(),
            "UK uses sort codes"
        );
        assert!(iban(&s("US12345")).is_err(), "not SEPA");
    }

    #[test]
    fn bics() {
        assert_eq!(bic("deutdeff").unwrap().as_deref(), Some("DEUTDEFF"));
        assert_eq!(bic("DEUTDEFF500").unwrap().as_deref(), Some("DEUTDEFF500"));
        assert_eq!(bic("  ").unwrap(), None);
        assert!(bic("DEUTDE").is_err());
        assert!(bic("1EUTDEFF").is_err());
    }

    #[test]
    fn every_test_card_is_valid_and_has_a_brand() {
        for pan in TEST_CARDS {
            let (_, brand) = card_number(&s(pan)).unwrap_or_else(|e| panic!("{pan}: {e}"));
            assert!(CardBrand::ALL.contains(&brand));
        }
        assert_eq!(
            card_number(&s("4242 4242 4242 4242")).unwrap().1,
            CardBrand::Visa
        );
        assert_eq!(
            card_number(&s("5555555555554444")).unwrap().1,
            CardBrand::Mastercard
        );
        assert_eq!(
            card_number(&s("378282246310005")).unwrap().1,
            CardBrand::Amex
        );
        assert_eq!(
            card_number(&s("6011111111111117")).unwrap().1,
            CardBrand::Discover
        );
    }

    #[test]
    fn refuses_non_test_cards() {
        assert!(card_number(&s("4242424242424241")).is_err(), "fails Luhn");
        // Passes Luhn but isn't a published test number.
        assert!(luhn("4000000000000077"));
        assert!(card_number(&s("4000000000000077")).is_err());
    }

    #[test]
    fn expiry() {
        let today = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        assert!(
            card_expiry(11, 2026, today).is_ok(),
            "valid to the end of the month"
        );
        assert!(card_expiry(12, 2030, today).is_ok());
        assert!(card_expiry(10, 2026, today).is_err());
        assert!(card_expiry(13, 2030, today).is_err());
        assert!(card_expiry(1, 30, today).is_err());
    }

    #[test]
    fn errors_never_contain_the_value() {
        let pan = "4000000000000077";
        let e = card_number(&s(pan)).unwrap_err();
        assert!(!e.contains(pan));
        let e = iban(&s("DE89370400440532013001")).unwrap_err();
        assert!(!e.contains("0532013001"));
    }
}
