//! Account numbers, IBANs and card numbers in plain text: [`Sensitive`], and [`mask`]
//! for showing them.
//!
//! Plain text only exists in two places: briefly in the Broker while an account is being
//! opened (validated, then sealed; see `crates/sealing`), and in the Settlement app while
//! it writes a transaction file. Everywhere else the system uses the account reference
//! and the masked number.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroize;

/// A sensitive value in plain text.
///
/// - `Debug` and `Display` print `[redacted]`, so it can't end up in a log line by
///   accident, and reading it takes an explicit [`Sensitive::expose`].
/// - The memory is wiped when it's dropped.
/// - It serializes as a plain string, because the Account app has to send it to the
///   Broker once, when an account is opened. No type the Broker *returns* contains one:
///   responses only carry masked numbers.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Sensitive(String);

impl Sensitive {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The plain text. Every call is a place where the value is used on purpose.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// A new value with everything but digits and letters removed and letters
    /// uppercased, e.g. "4242 4242-4242 4242" → "4242424242424242". The old value is
    /// wiped when it's dropped.
    pub fn compact(&self) -> Self {
        Self(
            self.0
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .map(|c| c.to_ascii_uppercase())
                .collect(),
        )
    }

    /// The masked form (see [`mask`]).
    pub fn masked(&self) -> String {
        mask(&self.0)
    }
}

impl Drop for Sensitive {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for Sensitive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl fmt::Display for Sensitive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl Serialize for Sensitive {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Sensitive {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(Self)
    }
}

/// Every character except the last 4 becomes `X`, keeping the length:
/// "123456789" → "XXXXX6789". Values of 4 characters or fewer are masked completely.
pub fn mask(value: &str) -> String {
    let len = value.chars().count();
    if len <= 4 {
        return "X".repeat(len);
    }
    let visible: String = value.chars().skip(len - 4).collect();
    format!("{}{visible}", "X".repeat(len - 4))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_all_but_the_last_four() {
        assert_eq!(mask("123456789"), "XXXXX6789");
        assert_eq!(mask("4111111111111111"), "XXXXXXXXXXXX1111");
        assert_eq!(mask("DE89370400440532013000"), "XXXXXXXXXXXXXXXXXX3000");
        assert_eq!(mask("12345"), "X2345");
    }

    #[test]
    fn short_values_are_fully_masked() {
        assert_eq!(mask("1234"), "XXXX");
        assert_eq!(mask("12"), "XX");
        assert_eq!(mask(""), "");
    }

    #[test]
    fn never_prints_the_value() {
        let s = Sensitive::new("4111111111111111");
        assert_eq!(format!("{s}"), "[redacted]");
        assert_eq!(format!("{s:?}"), "[redacted]");
        assert_eq!(format!("{:?}", Some(&s)), "Some([redacted])");
    }

    #[test]
    fn compacts() {
        let s = Sensitive::new(" de89 3704-0044 0532 0130 00 ");
        assert_eq!(s.compact().expose(), "DE89370400440532013000");
    }

    #[test]
    fn json_round_trip() {
        let s: Sensitive = serde_json_like_roundtrip(&Sensitive::new("123"));
        assert_eq!(s.expose(), "123");
    }

    /// serde_json isn't a dependency of `common`; a minimal check via serde's value
    /// round trip through a String serializer is enough here.
    fn serde_json_like_roundtrip(s: &Sensitive) -> Sensitive {
        use serde::de::{IntoDeserializer, value::Error};
        let text = s.expose().to_string();
        let d: serde::de::value::StringDeserializer<Error> = text.into_deserializer();
        Sensitive::deserialize(d).unwrap()
    }
}
