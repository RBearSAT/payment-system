//! Who the Bank is: one shared setting, read by the Broker (which issues the Bank's own
//! account and card numbers under it) and the Settlement app (the bank its ACH files
//! come from).
//!
//! - Country US, currency USD.
//! - `BANK_ROUTING_NUMBER`: the Bank's ABA routing number. Its deposit accounts are
//!   numbered under it, and it's the originating bank (ODFI) of every ACH file.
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
/// Issued card numbers: the BIN, a 7-digit serial and the Luhn check digit.
pub const CARD_NUMBER_LEN: usize = 16;
/// Issued deposit account numbers are this many digits.
pub const ACCOUNT_NUMBER_LEN: usize = 10;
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

    /// The card number for issued card `serial` (1 to 9,999,999): the BIN, the serial
    /// zero-padded to 7 digits, and the Luhn check digit.
    pub fn card_number(&self, serial: i64) -> Result<String, String> {
        if !(1..=9_999_999).contains(&serial) {
            return Err("the Bank has run out of card numbers".into());
        }
        let partial = format!("{}{serial:07}", self.card_bin);
        Ok(format!(
            "{partial}{}",
            account_rules::luhn_check_digit(&partial)
        ))
    }

    /// The account number for issued deposit account `serial`: 10 digits.
    pub fn account_number(serial: i64) -> Result<String, String> {
        let n = format!("{serial:010}");
        if serial <= 0 || n.len() != ACCOUNT_NUMBER_LEN {
            return Err("the Bank has run out of account numbers".into());
        }
        Ok(n)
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
        let pan = bank.card_number(1).unwrap();
        assert_eq!(pan.len(), CARD_NUMBER_LEN);
        assert!(pan.starts_with("920261100000001"));
        assert!(bank.issued_card(&pan));
        assert!(!bank.issued_card("4242424242424242"));
        assert!(account_rules::luhn_valid(&pan), "{pan}");
        assert!(bank.card_number(0).is_err());
        assert!(bank.card_number(10_000_000).is_err());
        // An issued card isn't accepted as an external one (it's not a test card).
        assert!(account_rules::card_number(&Sensitive::new(pan)).is_err());

        assert_eq!(
            BankIdentity::account_number(1_000_000_001).unwrap(),
            "1000000001"
        );
        assert!(BankIdentity::account_number(10_000_000_000).is_err());
        assert!(BankIdentity::account_number(0).is_err());
    }
}
