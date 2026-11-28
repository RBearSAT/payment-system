//! Reading the files the Bank sends: Bacs Standard 18 (GBP) and ISO 20022
//! `pain.001.001.09` (SEPA in EUR, and cross-border wires). A file is refused whole if
//! it's malformed or its totals don't add up; otherwise each payment in it becomes a
//! [`Payment`]. The file itself isn't kept: only what's needed to report on it (no
//! account numbers).

use common::{instructions::Rail, money};
use rust_decimal::Decimal;

const PAIN_001: &str = "urn:iso:std:iso:20022:tech:xsd:pain.001.001.09";
/// Bacs: at most £20 million a payment.
const BACS_MAX_MINOR: i64 = 2_000_000_000;
/// SEPA: at most €999,999,999.99 a payment.
const SEPA_MAX_MINOR: i64 = 99_999_999_999;

/// Who the mock is, to check files are addressed to it.
pub struct Identity {
    /// Our BIC: the debtor agent of every pain.001 payment.
    pub bic: String,
    /// The Bacs service user number we let the Bank send under.
    pub bacs_sun: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Payment {
    pub instruction_id: i64,
    pub amount_minor: i64,
    pub currency: String,
    /// The beneficiary's name, as the file gives it.
    pub beneficiary: String,
}

impl Payment {
    /// Why the (mock) beneficiary's bank turns it down, if it does: an amount ending in
    /// .13 ("account closed"), or a beneficiary called "REJECT ME".
    pub fn failure(&self) -> Option<&'static str> {
        let ends_in_13 = match money::decimals(&self.currency) {
            2 => self.amount_minor % 100 == 13,
            3 => self.amount_minor % 1_000 == 130,
            _ => false,
        };
        if ends_in_13 {
            Some("account closed")
        } else if self.beneficiary.trim().eq_ignore_ascii_case("REJECT ME") {
            Some("beneficiary bank rejected")
        } else {
            None
        }
    }
}

pub fn parse(
    rail: Rail,
    contents: &str,
    me: &Identity,
    supported: impl Fn(&str) -> bool,
) -> Result<Vec<Payment>, String> {
    let payments = match rail {
        Rail::Bacs => bacs(contents, me)?,
        Rail::Sepa => pain_001(contents, me, Scheme::Sepa, &supported)?,
        Rail::Wire => pain_001(contents, me, Scheme::Wire, &supported)?,
        other => return Err(format!("the correspondent doesn't take {other} files")),
    };
    if payments.is_empty() {
        return Err("the file has no payments".into());
    }
    let mut ids: Vec<i64> = payments.iter().map(|p| p.instruction_id).collect();
    ids.sort_unstable();
    if ids.windows(2).any(|w| w[0] == w[1]) {
        return Err("the file pays the same instruction twice".into());
    }
    Ok(payments)
}

// ---- Bacs Standard 18 ----

fn bacs(contents: &str, me: &Identity) -> Result<Vec<Payment>, String> {
    if !contents.is_ascii() {
        return Err("a Bacs file is plain ASCII".into());
    }
    let lines: Vec<&str> = contents.lines().collect();
    let vol1 = lines.first().ok_or("the file is empty")?;
    if vol1.len() != 80 || !vol1.starts_with("VOL1") {
        return Err("a Bacs file starts with a VOL1 label".into());
    }
    if vol1[31..37] != me.bacs_sun {
        return Err(format!(
            "VOL1 names service user {}, not ours ({})",
            vol1[31..37].trim(),
            me.bacs_sun
        ));
    }
    let utl1 = lines
        .iter()
        .find(|l| l.starts_with("UTL1"))
        .ok_or("the file has no UTL1 trailer")?;
    let field = |l: &str, from: usize, to: usize, what: &str| -> Result<i64, String> {
        l.get(from..to)
            .filter(|f| f.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|f| f.parse().ok())
            .ok_or_else(|| format!("{what} isn't a number"))
    };
    let utl_debits = field(utl1, 4, 17, "the UTL1 debit total")?;
    let utl_credits = field(utl1, 17, 30, "the UTL1 credit total")?;
    let utl_debit_count = field(utl1, 30, 37, "the UTL1 debit count")?;
    let utl_credit_count = field(utl1, 37, 44, "the UTL1 credit count")?;

    let mut payments = Vec::new();
    let (mut contra_total, mut contras) = (0i64, 0i64);
    let mut originator: Option<&str> = None;
    for (n, line) in lines.iter().enumerate() {
        if line.len() == 80 && ["VOL1", "HDR1", "UHL1", "EOF1", "UTL1"].contains(&&line[..4]) {
            continue;
        }
        let row = n + 1;
        if line.len() != 100 {
            return Err(format!(
                "line {row} is {} characters: Bacs records are 100 and labels 80",
                line.len()
            ));
        }
        let amount = field(line, 35, 46, &format!("the amount on line {row}"))?;
        if amount <= 0 {
            return Err(format!("line {row}: the amount must be more than 0"));
        }
        let from = &line[17..31];
        if *originator.get_or_insert(from) != from {
            return Err(format!(
                "line {row} comes from a different originating account"
            ));
        }
        let reference = line[64..82].trim();
        match (&line[15..17], reference == "CONTRA") {
            ("99", false) => {
                // The scheme's limit is per payment; the contra carries the whole file.
                if amount > BACS_MAX_MINOR {
                    return Err(format!("line {row}: a Bacs payment is at most £20,000,000"));
                }
                let id = reference
                    .strip_prefix("PI")
                    .and_then(|r| r.split(' ').next())
                    .and_then(|d| d.parse().ok())
                    .ok_or_else(|| format!("line {row}: the reference doesn't start PI<number>"))?;
                payments.push(Payment {
                    instruction_id: id,
                    amount_minor: amount,
                    currency: "GBP".into(),
                    beneficiary: line[82..100].trim().to_string(),
                });
            }
            ("17", true) => {
                // The contra must be against the account the payments come from.
                if line[..14] != line[17..31] {
                    return Err(format!(
                        "line {row}: the contra isn't against the originating account"
                    ));
                }
                contra_total += amount;
                contras += 1;
            }
            ("17", false) => {
                return Err(format!(
                    "line {row} is a direct debit: the correspondent only makes payments"
                ));
            }
            (code, _) => return Err(format!("line {row} has transaction code {code}")),
        }
    }
    let credits: i64 = payments.iter().map(|p| p.amount_minor).sum();
    if contra_total != credits {
        return Err(format!(
            "the contra ({contra_total}) doesn't balance the payments ({credits})"
        ));
    }
    if utl_debits != contra_total
        || utl_credits != credits
        || utl_debit_count != contras
        || utl_credit_count != payments.len() as i64
    {
        return Err("the UTL1 totals don't match the records".into());
    }
    Ok(payments)
}

// ---- pain.001.001.09 ----

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scheme {
    Sepa,
    Wire,
}

fn pain_001(
    contents: &str,
    me: &Identity,
    scheme: Scheme,
    supported: &dyn Fn(&str) -> bool,
) -> Result<Vec<Payment>, String> {
    let doc = roxmltree::Document::parse(contents).map_err(|e| format!("not valid XML: {e}"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "Document" || root.tag_name().namespace() != Some(PAIN_001) {
        return Err(format!(
            "not a pain.001.001.09 document (namespace {PAIN_001})"
        ));
    }
    let initiation = child(root, "CstmrCdtTrfInitn")?;
    let header = child(initiation, "GrpHdr")?;
    let count: usize = text(child(header, "NbOfTxs")?)
        .parse()
        .map_err(|_| "GrpHdr/NbOfTxs isn't a number")?;
    let control: Decimal = text(child(header, "CtrlSum")?)
        .parse()
        .map_err(|_| "GrpHdr/CtrlSum isn't a number")?;

    let mut payments = Vec::new();
    let mut sum = Decimal::ZERO;
    for info in children(initiation, "PmtInf") {
        let agent = child(info, "DbtrAgt")
            .and_then(|a| child(a, "FinInstnId"))
            .and_then(|f| child(f, "BICFI"))
            .map(text)
            .map_err(|_| "a PmtInf has no DbtrAgt BIC")?;
        if agent != me.bic {
            return Err(format!("the debtor agent is {agent}, not us ({})", me.bic));
        }
        if scheme == Scheme::Sepa {
            let level = child(info, "PmtTpInf")
                .and_then(|p| child(p, "SvcLvl"))
                .and_then(|s| child(s, "Cd"))
                .map(text);
            if level.as_deref() != Ok("SEPA") {
                return Err("a SEPA PmtInf has service level SEPA".into());
            }
        }
        for tx in children(info, "CdtTrfTxInf") {
            let end_to_end = child(tx, "PmtId")
                .and_then(|p| child(p, "EndToEndId"))
                .map(text)?;
            let id: i64 = end_to_end
                .strip_prefix("PI-")
                .and_then(|d| d.parse().ok())
                .ok_or_else(|| format!("EndToEndId {end_to_end} isn't PI-<number>"))?;
            let amount = child(tx, "Amt").and_then(|a| child(a, "InstdAmt"))?;
            let currency = amount.attribute("Ccy").ok_or("an InstdAmt has no Ccy")?;
            let value: Decimal = text(amount)
                .parse()
                .map_err(|_| format!("PI-{id}: the amount isn't a number"))?;
            let minor = to_minor(value, currency).map_err(|e| format!("PI-{id}: {e}"))?;
            match scheme {
                Scheme::Sepa if currency != "EUR" => {
                    return Err(format!("PI-{id}: SEPA payments are in EUR"));
                }
                Scheme::Sepa if minor > SEPA_MAX_MINOR => {
                    return Err(format!("PI-{id}: over the SEPA limit"));
                }
                Scheme::Wire if !supported(currency) => {
                    return Err(format!("PI-{id}: we don't pay in {currency}"));
                }
                Scheme::Wire
                    if child(tx, "CdtrAgt")
                        .and_then(|a| child(a, "FinInstnId"))
                        .and_then(|f| child(f, "BICFI"))
                        .is_err() =>
                {
                    return Err(format!("PI-{id}: a wire needs the beneficiary bank's BIC"));
                }
                _ => {}
            }
            let beneficiary = child(tx, "Cdtr").and_then(|c| child(c, "Nm")).map(text)?;
            sum += value;
            payments.push(Payment {
                instruction_id: id,
                amount_minor: minor,
                currency: currency.to_string(),
                beneficiary,
            });
        }
    }
    if payments.len() != count {
        return Err(format!(
            "GrpHdr/NbOfTxs says {count}, the file has {}",
            payments.len()
        ));
    }
    if sum != control {
        return Err(format!(
            "GrpHdr/CtrlSum says {control}, the payments add up to {sum}"
        ));
    }
    Ok(payments)
}

/// A major-unit amount in minor units, refusing more decimals than the currency has.
fn to_minor(value: Decimal, currency: &str) -> Result<i64, String> {
    let dp = money::decimals(currency);
    if value <= Decimal::ZERO {
        return Err("the amount must be more than 0".into());
    }
    if value.normalize().scale() > dp {
        return Err(format!("{currency} has {dp} decimal places"));
    }
    (value * Decimal::from(10_i64.pow(dp)))
        .trunc()
        .try_into()
        .map_err(|_| "the amount is too large".to_string())
}

fn children<'a, 'i>(
    node: roxmltree::Node<'a, 'i>,
    name: &'static str,
) -> impl Iterator<Item = roxmltree::Node<'a, 'i>> {
    node.children()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

fn child<'a, 'i>(
    node: roxmltree::Node<'a, 'i>,
    name: &'static str,
) -> Result<roxmltree::Node<'a, 'i>, String> {
    children(node, name)
        .next()
        .ok_or_else(|| format!("{} has no {name}", node.tag_name().name()))
}

fn text(node: roxmltree::Node) -> String {
    node.text().unwrap_or("").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> Identity {
        Identity {
            bic: "MOCKUS33XXX".into(),
            bacs_sun: "987654".into(),
        }
    }

    fn pain(ccy: &str, amount: &str, name: &str, ctrl: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Document xmlns="{PAIN_001}"><CstmrCdtTrfInitn>
<GrpHdr><MsgId>M</MsgId><NbOfTxs>1</NbOfTxs><CtrlSum>{ctrl}</CtrlSum></GrpHdr>
<PmtInf><PmtTpInf><SvcLvl><Cd>SEPA</Cd></SvcLvl></PmtTpInf>
<DbtrAgt><FinInstnId><BICFI>MOCKUS33XXX</BICFI></FinInstnId></DbtrAgt>
<CdtTrfTxInf><PmtId><EndToEndId>PI-7</EndToEndId></PmtId>
<Amt><InstdAmt Ccy="{ccy}">{amount}</InstdAmt></Amt>
<CdtrAgt><FinInstnId><BICFI>DEUTDEFFXXX</BICFI></FinInstnId></CdtrAgt>
<Cdtr><Nm>{name}</Nm></Cdtr></CdtTrfTxInf></PmtInf>
</CstmrCdtTrfInitn></Document>"#
        )
    }

    #[test]
    fn reads_a_sepa_file_and_its_failure_triggers() {
        let p = parse(
            Rail::Sepa,
            &pain("EUR", "10.50", "Hans", "10.50"),
            &me(),
            |_| true,
        )
        .unwrap();
        assert_eq!(p[0].instruction_id, 7);
        assert_eq!(p[0].amount_minor, 1_050);
        assert_eq!(p[0].failure(), None);
        let p = parse(
            Rail::Sepa,
            &pain("EUR", "10.13", "Hans", "10.13"),
            &me(),
            |_| true,
        )
        .unwrap();
        assert_eq!(p[0].failure(), Some("account closed"));
        let p = parse(
            Rail::Sepa,
            &pain("EUR", "9", "REJECT ME", "9"),
            &me(),
            |_| true,
        )
        .unwrap();
        assert_eq!(p[0].failure(), Some("beneficiary bank rejected"));
    }

    #[test]
    fn refuses_malformed_files() {
        let bad = [
            pain("EUR", "10.50", "Hans", "10.51"),   // totals don't match
            pain("GBP", "10.50", "Hans", "10.50"),   // SEPA isn't GBP
            pain("EUR", "10.505", "Hans", "10.505"), // too many decimals
            "<Document/>".into(),
            "not xml".into(),
        ];
        for b in bad {
            assert!(parse(Rail::Sepa, &b, &me(), |_| true).is_err(), "{b}");
        }
        // JPY has no decimals.
        assert!(
            parse(
                Rail::Wire,
                &pain("JPY", "100.5", "A", "100.5"),
                &me(),
                |_| true
            )
            .is_err()
        );
        let p = parse(Rail::Wire, &pain("JPY", "1013", "A", "1013"), &me(), |_| {
            true
        })
        .unwrap();
        assert_eq!((p[0].amount_minor, p[0].failure()), (1_013, None));
    }

    fn bacs_file(amount: i64, contra: i64, name: &str) -> String {
        let label = |t: &str| format!("{t:<80}\n");
        let rec = |dest: &str, code: &str, amt: i64, reference: &str, nm: &str| {
            format!(
                "{dest}0{code}40000112345678    {amt:011}{:<18}{reference:<18}{nm:<18}\n",
                "THE BANK"
            )
        };
        let mut s = label(&format!("VOL1000001 {:<20}987654", ""));
        s += &label("HDR1");
        s += &rec("20000087654321", "99", amount, "PI12 RENT", name);
        s += &rec("40000112345678", "17", contra, "CONTRA", "THE BANK");
        s += &label(&format!("UTL1{contra:013}{amount:013}{:07}{:07}", 1, 1));
        s
    }

    #[test]
    fn reads_bacs_and_checks_the_contra() {
        let p = parse(
            Rail::Bacs,
            &bacs_file(5_000, 5_000, "JOHN SMITH"),
            &me(),
            |_| true,
        )
        .unwrap();
        assert_eq!(
            p,
            vec![Payment {
                instruction_id: 12,
                amount_minor: 5_000,
                currency: "GBP".into(),
                beneficiary: "JOHN SMITH".into()
            }]
        );
        assert!(parse(Rail::Bacs, &bacs_file(5_000, 4_000, "J"), &me(), |_| true).is_err());
        // The contra can be over £20m (it's the file's total); a payment can't.
        assert!(
            parse(
                Rail::Bacs,
                &bacs_file(2_000_000_000, 2_000_000_000, "A"),
                &me(),
                |_| true
            )
            .is_ok()
        );
        assert!(
            parse(
                Rail::Bacs,
                &bacs_file(2_000_000_001, 2_000_000_001, "A"),
                &me(),
                |_| true
            )
            .is_err()
        );
        assert!(parse(Rail::Bacs, "VOL1", &me(), |_| true).is_err());
    }
}
