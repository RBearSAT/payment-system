//! Free-text fields in CSV files (the check file), kept from being read as formulas.

/// A free-text CSV field: quoted when it has a comma or quote, line breaks turned into
/// spaces, and kept from being read as a formula.
pub(super) fn field(out: &mut String, text: &str) {
    let text = text.replace(['\r', '\n'], " ");
    let guarded = if looks_like_formula(&text) {
        format!("'{text}")
    } else {
        text
    };
    if guarded.contains([',', '"']) {
        out.push('"');
        out.push_str(&guarded.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(&guarded);
    }
}

/// Whether a spreadsheet might run this cell as a formula (OWASP's CSV injection list):
/// it starts with a tab or another control character, or its first visible character is
/// `=`, `+`, `-` or `@` (spreadsheets skip leading spaces), or the full-width form of one,
/// which some Excel locales accept too.
fn looks_like_formula(text: &str) -> bool {
    if text.starts_with(char::is_control) {
        return true;
    }
    text.trim_start().starts_with([
        '=', '+', '-', '@', '\u{FF1D}', '\u{FF0B}', '\u{FF0D}', '\u{FF20}',
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formulas_are_neutralised() {
        for risky in [
            "=SUM(A1)",
            "+cmd",
            "-2+3",
            "@SUM(A1)",
            "\t=SUM(A1)",
            "\u{0}=1",
            "  =SUM(A1)",
            "\u{FF1D}SUM(A1)",
            "\u{FF20}x",
        ] {
            let mut out = String::new();
            field(&mut out, risky);
            assert!(out.starts_with('\''), "{risky:?} -> {out:?}");
        }
        for safe in ["Jane Doe", "Order 9", "a=b", "x-y", "O'Brien"] {
            let mut out = String::new();
            field(&mut out, safe);
            assert_eq!(out, safe);
        }
        // A value that needs quoting too keeps both protections.
        let mut out = String::new();
        field(&mut out, "\t=1,2");
        assert_eq!(out, "\"'\t=1,2\"");
        // Quotes are doubled, line breaks flattened.
        let mut out = String::new();
        field(&mut out, "Order 9, \"gift\"\nnext");
        assert_eq!(out, "\"Order 9, \"\"gift\"\" next\"");
    }
}
