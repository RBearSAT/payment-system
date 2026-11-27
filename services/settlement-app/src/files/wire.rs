//! Cross-border wires: ISO 20022 `pain.001.001.09` to the correspondent bank, which
//! sends each payment on over SWIFT.
//!
//! One `PmtInf` per instruction, paid from the Bank's nostro in the payment's currency
//! (`DbtrAcct` is `{NOSTRO_ID}-{CCY}`, `DbtrAgt` the correspondent's BIC). Each payment
//! names the beneficiary's bank by BIC (a wire needs one), the beneficiary's country and
//! account number, and charges are shared (`SHAR`). Amounts have the currency's own
//! decimals (none for yen). The group's `CtrlSum` adds up every amount as written,
//! whatever its currency, as ISO 20022 defines it.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use zeroize::Zeroizing;

use super::{
    OpenedItem, OpenedParty, Originator, decimal, next_business_day,
    sepa::{close, element, open, party, sepa_text},
};

const NAMESPACE: &str = "urn:iso:std:iso:20022:tech:xsd:pain.001.001.09";

pub fn build(
    batch_id: i64,
    items: &[OpenedItem],
    o: &Originator,
    now: DateTime<Utc>,
) -> Result<Zeroizing<String>, String> {
    let mut out = Zeroizing::new(String::with_capacity(1_500 + items.len() * 2_200));
    let total: Decimal = items
        .iter()
        .map(|i| decimal(i.instruction.amount_minor, &i.instruction.currency))
        .sum();
    let execution = next_business_day(now.date_naive())
        .format("%Y-%m-%d")
        .to_string();

    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!("<Document xmlns=\"{NAMESPACE}\">\n"));
    open(&mut out, 2, "CstmrCdtTrfInitn");
    open(&mut out, 4, "GrpHdr");
    element(
        &mut out,
        6,
        "MsgId",
        &format!("PS-W{batch_id}-{}", now.format("%Y%m%d%H%M%S")),
    );
    element(
        &mut out,
        6,
        "CreDtTm",
        &now.format("%Y-%m-%dT%H:%M:%S").to_string(),
    );
    element(&mut out, 6, "NbOfTxs", &items.len().to_string());
    element(&mut out, 6, "CtrlSum", &total.to_string());
    open(&mut out, 6, "InitgPty");
    element(&mut out, 8, "Nm", &sepa_text(&o.name, 70));
    close(&mut out, 6, "InitgPty");
    close(&mut out, 4, "GrpHdr");

    for item in items {
        let i = &item.instruction;
        let currency = i.currency.as_str();
        if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(format!("instruction {} has no currency code", i.id));
        }
        let amount = decimal(i.amount_minor, currency).to_string();
        let bic = item.creditor.party.details.bic.as_deref().ok_or_else(|| {
            format!(
                "{} has no BIC: a wire needs one",
                item.creditor.party.account_ref
            )
        })?;
        open(&mut out, 4, "PmtInf");
        element(&mut out, 6, "PmtInfId", &format!("PI-{}", i.id));
        element(&mut out, 6, "PmtMtd", "TRF");
        element(&mut out, 6, "NbOfTxs", "1");
        element(&mut out, 6, "CtrlSum", &amount);
        open(&mut out, 6, "ReqdExctnDt");
        element(&mut out, 8, "Dt", &execution);
        close(&mut out, 6, "ReqdExctnDt");
        party(&mut out, 6, "Dbtr", &item.debtor);
        open(&mut out, 6, "DbtrAcct");
        open(&mut out, 8, "Id");
        open(&mut out, 10, "Othr");
        element(&mut out, 12, "Id", item.debtor.number.expose());
        close(&mut out, 10, "Othr");
        close(&mut out, 8, "Id");
        element(&mut out, 8, "Ccy", currency);
        close(&mut out, 6, "DbtrAcct");
        open(&mut out, 6, "DbtrAgt");
        open(&mut out, 8, "FinInstnId");
        element(&mut out, 10, "BICFI", &o.correspondent_bic);
        close(&mut out, 8, "FinInstnId");
        close(&mut out, 6, "DbtrAgt");
        element(&mut out, 6, "ChrgBr", "SHAR");

        open(&mut out, 6, "CdtTrfTxInf");
        open(&mut out, 8, "PmtId");
        element(&mut out, 10, "EndToEndId", &format!("PI-{}", i.id));
        close(&mut out, 8, "PmtId");
        open(&mut out, 8, "Amt");
        out.push_str(&format!(
            "          <InstdAmt Ccy=\"{currency}\">{amount}</InstdAmt>\n"
        ));
        close(&mut out, 8, "Amt");
        open(&mut out, 8, "CdtrAgt");
        open(&mut out, 10, "FinInstnId");
        element(&mut out, 12, "BICFI", bic);
        close(&mut out, 10, "FinInstnId");
        close(&mut out, 8, "CdtrAgt");
        open(&mut out, 8, "Cdtr");
        element(
            &mut out,
            10,
            "Nm",
            &sepa_text(&item.creditor.party.name, 70),
        );
        if let Some(country) = item.creditor.party.details.country.as_deref() {
            open(&mut out, 10, "PstlAdr");
            element(&mut out, 12, "Ctry", country);
            close(&mut out, 10, "PstlAdr");
        }
        close(&mut out, 8, "Cdtr");
        account(&mut out, &item.creditor)?;
        let reference = sepa_text(&i.reference, 140);
        if !reference.is_empty() {
            open(&mut out, 8, "RmtInf");
            element(&mut out, 10, "Ustrd", &reference);
            close(&mut out, 8, "RmtInf");
        }
        close(&mut out, 6, "CdtTrfTxInf");
        close(&mut out, 4, "PmtInf");
    }

    close(&mut out, 2, "CstmrCdtTrfInitn");
    out.push_str("</Document>\n");
    Ok(out)
}

/// The beneficiary's account number (`Othr/Id`), written without a temporary copy.
fn account(out: &mut String, p: &OpenedParty) -> Result<(), String> {
    let number = p.number.expose();
    if number.is_empty() || number.len() > 34 || !number.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(format!(
            "{} has no valid account number",
            p.party.account_ref
        ));
    }
    open(out, 8, "CdtrAcct");
    open(out, 10, "Id");
    open(out, 12, "Othr");
    out.extend(std::iter::repeat_n(' ', 14));
    out.push_str("<Id>");
    out.push_str(number);
    out.push_str("</Id>\n");
    close(out, 12, "Othr");
    close(out, 10, "Id");
    close(out, 8, "CdtrAcct");
    Ok(())
}

#[cfg(test)]
mod tests {
    use common::{
        accounts::{AccountDetails, AccountKind, ForeignScheme},
        instructions::Rail,
    };

    use super::*;
    use crate::files::{own_account, test_data};

    fn abroad(
        account_ref: &str,
        name: &str,
        country: &str,
        bic: &str,
        number: &str,
    ) -> OpenedParty {
        test_data::party(
            account_ref,
            name,
            AccountKind::ForeignBank,
            AccountDetails {
                scheme: Some(ForeignScheme::Wire),
                country: Some(country.into()),
                bic: Some(bic.into()),
                ..Default::default()
            },
            number,
        )
    }

    fn file() -> Zeroizing<String> {
        let o = test_data::originator();
        let jpy = test_data::item(
            61,
            Rail::Wire,
            15_000,
            "JPY",
            "Order 7",
            own_account(Rail::Wire, &o, "JPY").unwrap(),
            abroad("EXT-00001009", "Tokyo Trading", "JP", "MHCBJPJT", "7654321"),
        );
        let cad = test_data::item(
            62,
            Rail::Wire,
            12_345,
            "CAD",
            "",
            own_account(Rail::Wire, &o, "CAD").unwrap(),
            abroad("EXT-00001010", "Maple Ltd", "CA", "ROYCCAT2", "0001234567"),
        );
        build(9, &[jpy, cad], &o, test_data::now()).unwrap()
    }

    #[test]
    fn amounts_have_their_currencys_decimals() {
        let f = file();
        assert!(
            f.contains("<InstdAmt Ccy=\"JPY\">15000</InstdAmt>"),
            "{}",
            &*f
        );
        assert!(f.contains("<InstdAmt Ccy=\"CAD\">123.45</InstdAmt>"));
        assert!(f.contains("<NbOfTxs>2</NbOfTxs>"));
        // 15000 + 123.45, as ISO 20022 adds them.
        assert!(f.contains("<CtrlSum>15123.45</CtrlSum>"));
    }

    #[test]
    fn paid_from_the_nostro_to_the_beneficiary_bank() {
        let f = file();
        assert!(f.contains("<Id>PST-NOSTRO-JPY</Id>"));
        assert!(f.contains("<Ccy>JPY</Ccy>"));
        assert_eq!(
            f.matches("<BICFI>MOCKUS33XXX</BICFI>").count(),
            2,
            "the debtor's bank"
        );
        assert!(f.contains("<BICFI>MHCBJPJT</BICFI>"));
        assert!(f.contains("<Ctry>JP</Ctry>"));
        assert!(f.contains("<Id>7654321</Id>"));
        assert!(f.contains("<EndToEndId>PI-61</EndToEndId>"));
        assert!(f.contains("<ChrgBr>SHAR</ChrgBr>"));
        assert_eq!(f.matches("<RmtInf>").count(), 1, "no empty remittance info");
    }

    #[test]
    fn refuses_a_payee_without_a_bic() {
        let o = test_data::originator();
        let mut no_bic = abroad("EXT-1", "X", "JP", "MHCBJPJT", "1");
        no_bic.party.details.bic = None;
        let i = test_data::item(
            1,
            Rail::Wire,
            1,
            "JPY",
            "",
            own_account(Rail::Wire, &o, "JPY").unwrap(),
            no_bic,
        );
        assert!(
            build(1, &[i], &o, test_data::now())
                .unwrap_err()
                .contains("BIC")
        );
    }
}
