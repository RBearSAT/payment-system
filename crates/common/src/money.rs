//! Converting between what people type ("1,234.50") and what the Broker stores
//! (whole minor units: 123450), using each currency's real number of decimals.

/// How many decimal places a currency's minor unit has (ISO 4217). Most have 2;
/// the exceptions are listed explicitly.
pub fn decimals(currency: &str) -> u32 {
    match currency {
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF" | "UGX"
        | "UYI" | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        _ => 2,
    }
}

/// Parse a typed amount like "125.5", "1,234.50" or "1000" into minor units.
///
/// A comma may only separate thousands, in groups of exactly three digits. Much of the
/// world writes 1.50 as "1,50": ignoring that comma would make it 150.00, so it's refused
/// rather than guessed at.
///
/// `currency` must already be uppercase (e.g. "USD").
pub fn parse_amount(input: &str, currency: &str) -> Result<i64, String> {
    let places = decimals(currency);
    let typed = input.trim();
    if typed.is_empty() {
        return Err("enter an amount".into());
    }
    if typed.starts_with('-') {
        return Err("amount must be greater than zero".into());
    }

    let (whole, fraction) = typed.split_once('.').unwrap_or((typed, ""));
    // With three decimals, "1,234" is as likely 1.234 as 1234: it needs its point.
    let unclear = places == 3 && !typed.contains('.');
    if typed.contains(',') && (unclear || fraction.contains(',') || !grouped(whole)) {
        let how = match places {
            0 => "(example: 1,234)",
            3 => "and a point for decimals (example: 1,234.500)",
            _ => "and a point for decimals (example: 1,234.50)",
        };
        return Err(format!(
            "{input:?} isn't a clear amount: use commas only between thousands {how}"
        ));
    }
    let whole = whole.replace(',', "");
    let all_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty()) || !all_digits(&whole) || !all_digits(fraction) {
        return Err(format!("{input:?} isn't a valid amount (example: 125.50)"));
    }
    if fraction.len() > places as usize {
        return Err(match places {
            0 => format!("{currency} amounts can't have decimals"),
            n => format!("{currency} amounts have at most {n} decimal places"),
        });
    }

    let too_big = || "amount is too large".to_string();
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| too_big())?
    };
    // Pad the fraction to full precision: "5" with 2 places means 50.
    let fraction: i64 = format!("{fraction:0<width$}", width = places as usize)
        .parse()
        .unwrap_or(0);
    whole
        .checked_mul(10_i64.pow(places))
        .and_then(|w| w.checked_add(fraction))
        .ok_or_else(too_big)
}

/// Whether `whole` is digits with a comma before every three, as "1,234,567" is. A first
/// group starting with 0 isn't: "0,150" is somebody's 0.150.
fn grouped(whole: &str) -> bool {
    let digits = |g: &str| g.bytes().all(|b| b.is_ascii_digit());
    let mut groups = whole.split(',');
    groups
        .next()
        .is_some_and(|g| (1..=3).contains(&g.len()) && digits(g) && !g.starts_with('0'))
        && groups.all(|g| g.len() == 3 && digits(g))
}

/// Format minor units for display: 123450 USD → "1,234.50", 5000 JPY → "5,000".
pub fn format_amount(minor: i64, currency: &str) -> String {
    let places = decimals(currency);
    let scale = 10_u64.pow(places);
    let sign = if minor < 0 { "-" } else { "" };
    let abs = minor.unsigned_abs();
    let whole = group_thousands(abs / scale);
    match places {
        0 => format!("{sign}{whole}"),
        n => format!("{sign}{whole}.{:0width$}", abs % scale, width = n as usize),
    }
}

fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_two_decimal_currencies() {
        assert_eq!(parse_amount("125.50", "USD"), Ok(12_550));
        assert_eq!(parse_amount("125.5", "USD"), Ok(12_550));
        assert_eq!(parse_amount("125", "USD"), Ok(12_500));
        assert_eq!(parse_amount(" 1,234.05 ", "EUR"), Ok(123_405));
        assert_eq!(parse_amount(".99", "GBP"), Ok(99));
        assert_eq!(parse_amount("7.", "GBP"), Ok(700));
    }

    #[test]
    fn respects_other_precisions() {
        assert_eq!(parse_amount("5000", "JPY"), Ok(5_000));
        assert!(parse_amount("5000.5", "JPY").is_err());
        assert_eq!(parse_amount("1.234", "KWD"), Ok(1_234));
        assert!(parse_amount("1.2345", "KWD").is_err());
    }

    /// "1,50" was once taken for 150.00.
    #[test]
    fn commas_only_between_thousands() {
        for (typed, minor) in [
            ("1,234", 123_400),
            ("10,000.00", 1_000_000),
            ("1,234,567.8", 123_456_780),
            ("999,999", 99_999_900),
        ] {
            assert_eq!(parse_amount(typed, "USD"), Ok(minor), "{typed}");
        }
        for typed in [
            "1,50", "1,5", "10,00", "1,2345", "1234,567", "1,,000", "1,234,5", "1,234,50", ",50",
            ",500", "1,", "1.234,50", "1.2,3", "1.,5", "0,150", "0,50", "000,100", "1, 234",
            "-1,50", ",", "1,23a",
        ] {
            for currency in ["USD", "JPY", "KWD"] {
                assert!(parse_amount(typed, currency).is_err(), "{typed} {currency}");
            }
        }
        assert_eq!(parse_amount("5,000", "JPY"), Ok(5_000));
        assert_eq!(parse_amount("1,234.500", "KWD"), Ok(1_234_500));
        assert!(parse_amount("1,234", "KWD").is_err());
        let said = parse_amount("1,50", "USD").unwrap_err();
        assert!(said.contains("1,234.50"), "{said}");
        let said = parse_amount("1,50", "JPY").unwrap_err();
        assert!(!said.contains("decimals"), "{said}");
    }

    #[test]
    fn rejects_junk() {
        for bad in [
            "", "  ", ".", "-5", "abc", "1.2.3", "12.345", "$5", "1e3", "１２",
        ] {
            assert!(
                parse_amount(bad, "USD").is_err(),
                "{bad:?} should be rejected"
            );
        }
        assert!(parse_amount("99999999999999999999", "USD").is_err());
    }

    #[test]
    fn formats() {
        assert_eq!(format_amount(12_550, "USD"), "125.50");
        assert_eq!(format_amount(5, "USD"), "0.05");
        assert_eq!(format_amount(123_456_789, "USD"), "1,234,567.89");
        assert_eq!(format_amount(5_000, "JPY"), "5,000");
        assert_eq!(format_amount(1_234, "KWD"), "1.234");
        assert_eq!(format_amount(-12_550, "USD"), "-125.50");
    }

    #[test]
    fn round_trips() {
        for (minor, cur) in [
            (1, "USD"),
            (100_000, "EUR"),
            (999_999_999_999, "USD"),
            (7, "JPY"),
            (1_234_567, "JPY"),
            (1_234_567, "KWD"),
        ] {
            assert_eq!(parse_amount(&format_amount(minor, cur), cur), Ok(minor));
        }
    }
}
