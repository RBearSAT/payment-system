//! Who the Bank is: one shared setting, read by the Broker (which issues the Bank's own
//! account and card numbers under it) and the Settlement app (the bank its ACH files
//! come from).
//!
//! - Country US, currency USD.
//! - `BANK_ROUTING_NUMBER`: the Bank's ABA routing number. Its deposit accounts are
//!   numbered under it, and it's the originating bank (ODFI) of every ACH file.
//!
//! Issued numbers are **random** (from the OS's generator), not counted up, so one
//! account's number says nothing about another's, nor how many there are. The Broker
//! keeps them unique (a keyed fingerprint of each, under a unique index) and draws again
//! on the rare clash.
//! - `BANK_CARD_BIN`: the 8-digit prefix (BIN) of the cards the Bank issues, on its own
//!   made-up card network. It starts with 9, which no real network uses (Visa 4,
//!   Mastercard 51–55 and 2221–2720, Amex 34 and 37, Discover 6), so no card the Bank
//!   issues can match a live card. An external card inside it is refused: it would be
//!   one of the Bank's own.
//!
//! Both default to test values.

use crate::account_rules;

pub const COUNTRY: &str = "US";
pub const CURRENCY: &str = "USD";
/// A test routing number with a valid ABA checksum.
pub const DEFAULT_ROUTING_NUMBER: &str = "091000019";
pub const DEFAULT_CARD_BIN: &str = "92026110";
/// Issued card numbers: the BIN, 7 random digits and the Luhn check digit.
pub const CARD_NUMBER_LEN: usize = 16;
/// How many card numbers the BIN holds (the 7 digits after it).
pub const CARD_NUMBERS: u64 = 10_000_000;
/// Issued deposit account numbers are this many digits, never starting with 0.
pub const ACCOUNT_NUMBER_LEN: usize = 10;
const ACCOUNT_NUMBER_MIN: u64 = 1_000_000_000;
const ACCOUNT_NUMBER_MAX: u64 = 9_999_999_999;
/// Issued cards expire this many years after they're issued.
pub const CARD_YEARS: u16 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankIdentity {
    pub routing_number: String,
    pub card_bin: String,
}

impl Default for BankIdentity {
    fn default() -> Self {
        Self {
            routing_number: DEFAULT_ROUTING_NUMBER.into(),
            card_bin: DEFAULT_CARD_BIN.into(),
        }
    }
}

impl BankIdentity {
    pub fn new(routing_number: &str, card_bin: &str) -> Result<Self, String> {
        let routing_number = account_rules::routing_number(routing_number)
            .map_err(|e| format!("BANK_ROUTING_NUMBER: {e}"))?;
        let bin = card_bin.trim();
        if bin.len() != 8 || !bin.bytes().all(|b| b.is_ascii_digit()) || !bin.starts_with('9') {
            return Err("BANK_CARD_BIN must be 8 digits starting with 9".into());
        }
        Ok(Self {
            routing_number,
            card_bin: bin.into(),
        })
    }

    /// From `BANK_ROUTING_NUMBER` and `BANK_CARD_BIN`, with the test defaults.
    pub fn from_env() -> anyhow::Result<Self> {
        let get = |name: &str, default: &str| {
            std::env::var(name)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| default.into())
        };
        Self::new(
            &get("BANK_ROUTING_NUMBER", DEFAULT_ROUTING_NUMBER),
            &get("BANK_CARD_BIN", DEFAULT_CARD_BIN),
        )
        .map_err(anyhow::Error::msg)
    }

    /// Whether a card number is inside the Bank's own BIN.
    pub fn issued_card(&self, pan: &str) -> bool {
        pan.starts_with(&self.card_bin)
    }

    /// A new random card number: the BIN, 7 random digits and the Luhn check digit.
    pub fn random_card_number(&self) -> String {
        self.card_number(random_below(CARD_NUMBERS))
    }

    /// The card number with `body` (below [`CARD_NUMBERS`]) after the BIN.
    pub fn card_number(&self, body: u64) -> String {
        let partial = format!("{}{:07}", self.card_bin, body % CARD_NUMBERS);
        let check = account_rules::luhn_check_digit(&partial);
        format!("{partial}{check}")
    }

    /// A new random deposit account number: 10 digits, the first not 0.
    pub fn random_account_number() -> String {
        Self::account_number(
            ACCOUNT_NUMBER_MIN + random_below(ACCOUNT_NUMBER_MAX - ACCOUNT_NUMBER_MIN + 1),
        )
    }

    /// Deposit account number `n` (from 1,000,000,000 to 9,999,999,999).
    pub fn account_number(n: u64) -> String {
        debug_assert!((ACCOUNT_NUMBER_MIN..=ACCOUNT_NUMBER_MAX).contains(&n));
        n.clamp(ACCOUNT_NUMBER_MIN, ACCOUNT_NUMBER_MAX).to_string()
    }
}

/// A uniform random number below `bound` (> 0), from the OS. Values from the top of the
/// u64 range that would make some results likelier are drawn again.
fn random_below(bound: u64) -> u64 {
    let zone = u64::MAX - u64::MAX % bound;
    loop {
        let v = getrandom::u64().expect("the OS random number generator failed");
        if v < zone {
            return v % bound;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sensitive::Sensitive;

    #[test]
    fn checks_its_settings() {
        assert!(BankIdentity::new(DEFAULT_ROUTING_NUMBER, DEFAULT_CARD_BIN).is_ok());
        assert!(
            BankIdentity::new("091000018", DEFAULT_CARD_BIN).is_err(),
            "checksum"
        );
        for bin in ["42424242", "9202611", "920261100", "9202611x"] {
            assert!(
                BankIdentity::new(DEFAULT_ROUTING_NUMBER, bin).is_err(),
                "{bin}"
            );
        }
    }

    #[test]
    fn issues_numbers() {
        let bank = BankIdentity::default();
        let pan = bank.card_number(1);
        assert_eq!(pan.len(), CARD_NUMBER_LEN);
        assert!(pan.starts_with("920261100000001"));
        assert!(bank.issued_card(&pan));
        assert!(!bank.issued_card("4242424242424242"));
        assert!(account_rules::luhn_valid(&pan), "{pan}");
        assert!(bank.card_number(0).starts_with("920261100000000"));
        assert!(bank.card_number(9_999_999).starts_with("920261109999999"));
        // An issued card isn't accepted as an external one (it's not a test card).
        assert!(account_rules::card_number(&Sensitive::new(pan)).is_err());

        assert_eq!(BankIdentity::account_number(1_000_000_001), "1000000001");
        assert_eq!(BankIdentity::account_number(9_999_999_999), "9999999999");
    }

    #[test]
    fn issued_numbers_are_random() {
        let bank = BankIdentity::default();
        let pans: std::collections::HashSet<_> =
            (0..200).map(|_| bank.random_card_number()).collect();
        assert!(
            pans.len() > 190,
            "random, so clashes are rare: {}",
            pans.len()
        );
        for pan in &pans {
            assert_eq!(pan.len(), CARD_NUMBER_LEN);
            assert!(
                bank.issued_card(pan) && account_rules::luhn_valid(pan),
                "{pan}"
            );
        }
        let numbers: Vec<_> = (0..200)
            .map(|_| BankIdentity::random_account_number())
            .collect();
        for n in &numbers {
            assert_eq!(n.len(), ACCOUNT_NUMBER_LEN, "{n}");
            assert!(
                !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit()),
                "{n}"
            );
        }
        let unique: std::collections::HashSet<_> = numbers.iter().collect();
        assert_eq!(unique.len(), numbers.len());
        // Not counted up: two in a row aren't neighbours.
        let a: u64 = numbers[0].parse().unwrap();
        let b: u64 = numbers[1].parse().unwrap();
        assert!(a.abs_diff(b) > 1, "{a} {b}");
    }

    #[test]
    fn random_below_stays_below() {
        for bound in [1, 2, 7, 10, CARD_NUMBERS] {
            for _ in 0..100 {
                assert!(random_below(bound) < bound);
            }
        }
    }
}
