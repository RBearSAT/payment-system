//! Card batches (CSV). There's no industry standard for these, so this is a simple
//! processor-style batch: a header row, then one row per instruction with both sides.
//!
//! A card can be on either side, and the other side can be a card or a bank account:
//!
//! - a card **debtor** is charged (`charge`); a bank debtor is debited (`debit`);
//! - a card **creditor** is paid (`credit`, a push to card); a bank creditor is credited.
//!
//! Each side has the same columns; the ones that don't apply are empty. `bank_code` is the
//! routing number, sort code or BIC; `account_number` is the account number or IBAN.
//! Text that could be read as a spreadsheet formula is prefixed with `'`.

use common::accounts::AccountKind;
use zeroize::Zeroizing;

use super::{OpenedItem, OpenedParty};

const SIDE_COLUMNS: [&str; 8] = [
    "ref",
    "name",
    "type",
    "action",
    "card_number",
    "card_expiry",
    "bank_code",
    "account_number",
];

pub fn build(batch_id: i64, items: &[OpenedItem]) -> Result<Zeroizing<String>, String> {
    let mut out = Zeroizing::new(String::with_capacity(400 + items.len() * 400));
    // ---- Header ----
    let mut header = vec![
        "batch_id".to_string(),
        "instruction_id".into(),
        "kind".into(),
        "amount_minor".into(),
        "currency".into(),
        "reference".into(),
    ];
    for side in ["debtor", "creditor"] {
        header.extend(SIDE_COLUMNS.iter().map(|c| format!("{side}_{c}")));
    }
    out.push_str(&header.join(","));
    out.push('\n');

    // ---- Rows ----
    for item in items {
        let i = &item.instruction;
        if item.debtor.party.kind != AccountKind::Card
            && item.creditor.party.kind != AccountKind::Card
        {
            return Err(format!("instruction {} has no card", i.id));
        }
        out.push_str(&batch_id.to_string());
        out.push(',');
        out.push_str(&i.id.to_string());
        out.push(',');
        out.push_str(i.kind.as_str());
        out.push(',');
        out.push_str(&i.amount_minor.to_string());
        out.push(',');
        out.push_str(&i.currency);
        out.push(',');
        field(&mut out, &i.reference);
        side(&mut out, &item.debtor, true);
        side(&mut out, &item.creditor, false);
        out.push('\n');
    }
    Ok(out)
}

fn side(out: &mut String, p: &OpenedParty, is_debtor: bool) {
    let d = &p.party.details;
    let is_card = p.party.kind == AccountKind::Card;
    let action = match (is_card, is_debtor) {
        (true, true) => "charge",
        (false, true) => "debit",
        (_, false) => "credit",
    };
    out.push(',');
    field(out, &p.party.account_ref);
    out.push(',');
    field(out, &p.party.name);
    out.push(',');
    out.push_str(p.party.kind.as_str());
    out.push(',');
    out.push_str(action);
    out.push(',');
    if is_card {
        // Validated digits: written directly, nothing to escape.
        out.push_str(p.number.expose());
    }
    out.push(',');
    if let (Some(m), Some(y)) = (d.card_exp_month, d.card_exp_year) {
        out.push_str(&format!("{m:02}/{y}"));
    }
    out.push(',');
    let bank_code = d
        .routing_number
        .as_deref()
        .or(d.sort_code.as_deref())
        .or(d.bic.as_deref())
        .unwrap_or("");
    out.push_str(bank_code);
    out.push(',');
    if !is_card {
        out.push_str(p.number.expose());
    }
}

/// A free-text CSV field: quoted when it has a comma or quote, line breaks turned into
/// spaces, and kept from being read as a formula.
fn field(out: &mut String, text: &str) {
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
    use common::{accounts::UsAccountType, instructions::Rail};

    use super::*;
    use crate::files::test_data::*;

    #[test]
    fn rows_for_each_combination() {
        let items = vec![
            // Card charged, paid into a US bank account.
            item(
                71,
                Rail::Card,
                4_999,
                "USD",
                "Order 9, \"gift\"",
                card("ACC-00001007", "Jane Doe", "4242424242424242"),
                us(
                    "ACC-00001001",
                    "Acme Inc",
                    "021000021",
                    "123456789",
                    UsAccountType::Checking,
                ),
            ),
            // Refund pushed from an EU bank account to a card.
            item(
                72,
                Rail::Card,
                1_000,
                "EUR",
                "=SUM(A1)",
                eu(
                    "ACC-00001005",
                    "Shop GmbH",
                    "DE89370400440532013000",
                    Some("COBADEFFXXX"),
                ),
                card("ACC-00001007", "Jane Doe", "4242424242424242"),
            ),
        ];
        let f = build(7, &items).unwrap();
        let lines: Vec<&str> = f.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].split(',').count(), 6 + 2 * SIDE_COLUMNS.len());
        assert_eq!(
            lines[1],
            "7,71,transfer,4999,USD,\"Order 9, \"\"gift\"\"\",ACC-00001007,Jane Doe,card,charge,4242424242424242,12/2030,,,ACC-00001001,Acme Inc,us_bank,credit,,,021000021,123456789"
        );
        assert_eq!(
            lines[2],
            "7,72,transfer,1000,EUR,'=SUM(A1),ACC-00001005,Shop GmbH,eu_bank,debit,,,COBADEFFXXX,DE89370400440532013000,ACC-00001007,Jane Doe,card,credit,4242424242424242,12/2030,,"
        );
    }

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
    }

    #[test]
    fn needs_a_card() {
        let items = vec![item(
            1,
            Rail::Card,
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
                UsAccountType::Checking,
            ),
        )];
        assert!(build(7, &items).is_err());
    }
}
