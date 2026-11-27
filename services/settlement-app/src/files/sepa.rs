//! SEPA credit transfers: ISO 20022 `pain.001.001.09` (customer credit transfer
//! initiation) XML.
//!
//! One `PmtInf` (payment information block) per instruction, since every instruction
//! has its own debtor, each with one `CdtTrfTxInf` (the transfer to the creditor).
//! Service level `SEPA`, charges `SLEV`, requested execution date the next business
//! day. The debtor is the Bank's EUR nostro and its bank the correspondent (see
//! `own_account`); without a BIC, a creditor's bank is left out, as the EPC rulebook
//! allows.
//!
//! Text is limited to the SEPA character set (Latin letters, digits and `/-?:().,'+`
//! and space) and XML-escaped.

use chrono::{DateTime, Utc};
use zeroize::Zeroizing;

use super::{OpenedItem, OpenedParty, Originator, decimal_2, next_business_day};

const NAMESPACE: &str = "urn:iso:std:iso:20022:tech:xsd:pain.001.001.09";

pub fn build(
    batch_id: i64,
    items: &[OpenedItem],
    o: &Originator,
    now: DateTime<Utc>,
) -> Result<Zeroizing<String>, String> {
    let mut out = Zeroizing::new(String::with_capacity(1_500 + items.len() * 2_000));
    let total: i64 = items.iter().map(|i| i.instruction.amount_minor).sum();
    let execution = next_business_day(now.date_naive())
        .format("%Y-%m-%d")
        .to_string();

    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!("<Document xmlns=\"{NAMESPACE}\">\n"));
    out.push_str("  <CstmrCdtTrfInitn>\n");
    out.push_str("    <GrpHdr>\n");
    element(
        &mut out,
        6,
        "MsgId",
        &format!("PS-B{batch_id}-{}", now.format("%Y%m%d%H%M%S")),
    );
    element(
        &mut out,
        6,
        "CreDtTm",
        &now.format("%Y-%m-%dT%H:%M:%S").to_string(),
    );
    element(&mut out, 6, "NbOfTxs", &items.len().to_string());
    element(&mut out, 6, "CtrlSum", &decimal_2(total));
    out.push_str("      <InitgPty>\n");
    element(&mut out, 8, "Nm", &sepa_text(&o.name, 70));
    out.push_str("      </InitgPty>\n");
    out.push_str("    </GrpHdr>\n");

    for item in items {
        let i = &item.instruction;
        if i.currency != "EUR" {
            return Err(format!("instruction {} isn't in EUR", i.id));
        }
        let amount = decimal_2(i.amount_minor);
        out.push_str("    <PmtInf>\n");
        element(&mut out, 6, "PmtInfId", &format!("PI-{}", i.id));
        element(&mut out, 6, "PmtMtd", "TRF");
        element(&mut out, 6, "NbOfTxs", "1");
        element(&mut out, 6, "CtrlSum", &amount);
        out.push_str("      <PmtTpInf>\n        <SvcLvl>\n");
        element(&mut out, 10, "Cd", "SEPA");
        out.push_str("        </SvcLvl>\n      </PmtTpInf>\n");
        out.push_str("      <ReqdExctnDt>\n");
        element(&mut out, 8, "Dt", &execution);
        out.push_str("      </ReqdExctnDt>\n");
        party(&mut out, 6, "Dbtr", &item.debtor);
        account(&mut out, 6, "DbtrAcct", &item.debtor)?;
        agent(&mut out, 6, "DbtrAgt", &item.debtor, true);
        element(&mut out, 6, "ChrgBr", "SLEV");

        out.push_str("      <CdtTrfTxInf>\n");
        out.push_str("        <PmtId>\n");
        element(&mut out, 10, "EndToEndId", &format!("PI-{}", i.id));
        out.push_str("        </PmtId>\n");
        out.push_str("        <Amt>\n");
        out.push_str(&format!(
            "          <InstdAmt Ccy=\"EUR\">{amount}</InstdAmt>\n"
        ));
        out.push_str("        </Amt>\n");
        agent(&mut out, 8, "CdtrAgt", &item.creditor, false);
        party(&mut out, 8, "Cdtr", &item.creditor);
        account(&mut out, 8, "CdtrAcct", &item.creditor)?;
        let reference = sepa_text(&i.reference, 140);
        if !reference.is_empty() {
            out.push_str("        <RmtInf>\n");
            element(&mut out, 10, "Ustrd", &reference);
            out.push_str("        </RmtInf>\n");
        }
        out.push_str("      </CdtTrfTxInf>\n");
        out.push_str("    </PmtInf>\n");
    }

    out.push_str("  </CstmrCdtTrfInitn>\n</Document>\n");
    Ok(out)
}

pub(super) fn party(out: &mut String, indent: usize, tag: &str, p: &OpenedParty) {
    open(out, indent, tag);
    element(out, indent + 2, "Nm", &sepa_text(&p.party.name, 70));
    close(out, indent, tag);
}

fn account(out: &mut String, indent: usize, tag: &str, p: &OpenedParty) -> Result<(), String> {
    let iban = p.number.expose();
    if iban.len() < 15 || !iban.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!("{} has no valid IBAN", p.party.account_ref));
    }
    open(out, indent, tag);
    open(out, indent + 2, "Id");
    // Written directly (not via `element`) so no temporary copy of the IBAN is made;
    // a validated IBAN has nothing to escape.
    out.extend(std::iter::repeat_n(' ', indent + 4));
    out.push_str("<IBAN>");
    out.push_str(iban);
    out.push_str("</IBAN>\n");
    close(out, indent + 2, "Id");
    close(out, indent, tag);
    Ok(())
}

/// The party's bank. A debtor's bank is required (`NOTPROVIDED` without a BIC); a
/// creditor's is left out without one.
fn agent(out: &mut String, indent: usize, tag: &str, p: &OpenedParty, required: bool) {
    let bic = p.party.details.bic.as_deref();
    if bic.is_none() && !required {
        return;
    }
    open(out, indent, tag);
    open(out, indent + 2, "FinInstnId");
    match bic {
        Some(b) => element(out, indent + 4, "BICFI", b),
        None => {
            open(out, indent + 4, "Othr");
            element(out, indent + 6, "Id", "NOTPROVIDED");
            close(out, indent + 4, "Othr");
        }
    }
    close(out, indent + 2, "FinInstnId");
    close(out, indent, tag);
}

pub(super) fn open(out: &mut String, indent: usize, tag: &str) {
    out.extend(std::iter::repeat_n(' ', indent));
    out.push('<');
    out.push_str(tag);
    out.push_str(">\n");
}

pub(super) fn close(out: &mut String, indent: usize, tag: &str) {
    out.extend(std::iter::repeat_n(' ', indent));
    out.push_str("</");
    out.push_str(tag);
    out.push_str(">\n");
}

pub(super) fn element(out: &mut String, indent: usize, tag: &str, text: &str) {
    out.extend(std::iter::repeat_n(' ', indent));
    out.push('<');
    out.push_str(tag);
    out.push('>');
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out.push_str("</");
    out.push_str(tag);
    out.push_str(">\n");
}

/// Text in the SEPA (EPC basic Latin) character set, at most `max` characters.
pub(super) fn sepa_text(s: &str, max: usize) -> String {
    let allowed = "/-?:().,'+ ";
    deunicode::deunicode(s)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || allowed.contains(c) {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

#[cfg(test)]
mod tests {
    use common::instructions::Rail;

    use super::*;
    use crate::files::test_data::*;

    fn file() -> Zeroizing<String> {
        let items = vec![
            item(
                61,
                Rail::Sepa,
                123_456,
                "EUR",
                "Rechnung <42> & Co",
                eu(
                    "ACC-00001005",
                    "Jürgen Müller",
                    "DE89370400440532013000",
                    Some("COBADEFFXXX"),
                ),
                eu(
                    "ACC-00001006",
                    "Café Lumière",
                    "FR1420041010050500013M02606",
                    None,
                ),
            ),
            item(
                62,
                Rail::Sepa,
                50,
                "EUR",
                "",
                eu(
                    "ACC-00001006",
                    "Café Lumière",
                    "FR1420041010050500013M02606",
                    None,
                ),
                eu(
                    "ACC-00001005",
                    "Jürgen Müller",
                    "DE89370400440532013000",
                    Some("COBADEFFXXX"),
                ),
            ),
        ];
        build(7, &items, &originator(), now()).unwrap()
    }

    #[test]
    fn group_header_totals() {
        let f = file();
        assert!(f.contains("<Document xmlns=\"urn:iso:std:iso:20022:tech:xsd:pain.001.001.09\">"));
        assert!(f.contains("<MsgId>PS-B7-20261126101500</MsgId>"));
        assert!(f.contains("<NbOfTxs>2</NbOfTxs>"));
        assert!(f.contains("<CtrlSum>1235.06</CtrlSum>"));
        assert!(f.contains("<Dt>2026-11-27</Dt>"));
    }

    #[test]
    fn transfers() {
        let f = file();
        assert_eq!(f.matches("<PmtInf>").count(), 2);
        assert!(f.contains("<IBAN>DE89370400440532013000</IBAN>"));
        assert!(f.contains("<IBAN>FR1420041010050500013M02606</IBAN>"));
        assert!(f.contains("<InstdAmt Ccy=\"EUR\">1234.56</InstdAmt>"));
        assert!(f.contains("<BICFI>COBADEFFXXX</BICFI>"));
        // No BIC: the debtor's bank is NOTPROVIDED, the creditor's is left out.
        assert_eq!(f.matches("<Id>NOTPROVIDED</Id>").count(), 1);
        assert!(f.contains("<Nm>Jurgen Muller</Nm>"));
        assert!(f.contains("<Nm>Cafe Lumiere</Nm>"));
        // Outside the SEPA character set: replaced, never passed through.
        assert!(f.contains("<Ustrd>Rechnung 42 Co</Ustrd>"));
        assert!(!f.contains("&amp;"));
        assert_eq!(f.matches("<RmtInf>").count(), 1, "no empty remittance info");
    }

    #[test]
    fn elements_are_well_formed() {
        let f = file();
        for tag in [
            "PmtInf",
            "CdtTrfTxInf",
            "DbtrAcct",
            "CdtrAcct",
            "Dbtr",
            "Cdtr",
        ] {
            assert_eq!(
                f.matches(&format!("<{tag}>")).count(),
                f.matches(&format!("</{tag}>")).count(),
                "{tag}"
            );
        }
        let mut escaped = String::new();
        element(&mut escaped, 0, "Nm", "A&B <C>");
        assert_eq!(escaped, "<Nm>A&amp;B &lt;C&gt;</Nm>\n");
    }
}
