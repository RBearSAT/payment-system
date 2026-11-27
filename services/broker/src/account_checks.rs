//! The rule that ties instructions to accounts. Both the debtor ("from") and creditor
//! ("to") accounts must:
//!
//! - exist and be active;
//! - hold the instruction's currency, if they're bank accounts (a card takes any);
//! - not have expired, if they're cards;
//!
//! and there must be a payment rail between them (US↔US, UK↔UK, EU↔EU, or a card on
//! either side), with the amount within that rail's limit.
//!
//! It's checked when an instruction is created and again when its transaction file is
//! about to be written (an account may have been frozen or closed in between). Once an
//! instruction is submitted, the bank's result (complete / fail) is always accepted.
//!
//! The accounts are read with `FOR SHARE` inside the caller's transaction: that locks
//! them against status changes until the transaction ends, so an account can't be
//! frozen or closed between the check and the insert/update.

use std::collections::HashMap;

use chrono::NaiveDate;
use common::{
    account_rules::card_expired,
    accounts::{AccountKind, AccountStatus},
    instructions::{InstructionKind, Rail},
    money,
};
use sqlx::PgConnection;

use crate::error::AppError;

/// What the check needs to know about an account.
#[derive(Debug, Clone)]
pub struct PartyAccount {
    pub kind: AccountKind,
    pub currency: String,
    pub status: AccountStatus,
    /// Cards only: (month, year).
    pub card_expiry: Option<(u8, u16)>,
}

#[derive(sqlx::FromRow)]
struct AccountRow {
    account_ref: String,
    kind: String,
    currency: String,
    status: String,
    card_exp_month: Option<i16>,
    card_exp_year: Option<i16>,
}

/// Load and lock (`FOR SHARE`) the accounts with these references. Missing ones are
/// simply absent from the map.
pub async fn load(
    conn: &mut PgConnection,
    refs: &[&str],
) -> Result<HashMap<String, PartyAccount>, AppError> {
    // ORDER BY: always lock rows in the same order, so concurrent requests can't deadlock.
    let rows = sqlx::query_as::<_, AccountRow>(
        "SELECT account_ref, kind, currency, status, card_exp_month, card_exp_year
         FROM accounts
         WHERE account_ref = ANY($1)
         ORDER BY account_ref
         FOR SHARE",
    )
    .bind(refs)
    .fetch_all(conn)
    .await?;

    rows.into_iter()
        .map(|r| {
            // The table's CHECKs keep these in range (1-12, 2000-2100); a value outside
            // it is refused here rather than wrapped into a different date.
            let card_expiry = match (r.card_exp_month, r.card_exp_year) {
                (Some(m), Some(y)) => match (u8::try_from(m), u16::try_from(y)) {
                    (Ok(m), Ok(y)) => Some((m, y)),
                    _ => {
                        return Err(AppError::Internal(format!(
                            "account {}: card expiry {m}/{y} is out of range",
                            r.account_ref
                        )));
                    }
                },
                _ => None,
            };
            Ok((
                r.account_ref,
                PartyAccount {
                    kind: r.kind.parse().map_err(AppError::Internal)?,
                    currency: r.currency,
                    status: r.status.parse().map_err(AppError::Internal)?,
                    card_expiry,
                },
            ))
        })
        .collect()
}

/// What the check needs to know about an instruction.
pub struct Parties<'a> {
    pub kind: InstructionKind,
    pub currency: &'a str,
    pub amount_minor: i64,
    pub debtor: &'a str,
    pub creditor: &'a str,
}

/// Load the two accounts and check them. `Ok(Ok(rail))` if they're fine,
/// `Ok(Err(reason))` if not (the reason is safe to show users), or `Err` if the database
/// failed.
pub async fn check(
    conn: &mut PgConnection,
    p: &Parties<'_>,
    today: NaiveDate,
) -> Result<Result<Rail, String>, AppError> {
    let accounts = load(conn, &[p.debtor, p.creditor]).await?;
    Ok(evaluate(p, &accounts, today))
}

/// The rule itself, on accounts already loaded.
pub fn evaluate(
    p: &Parties<'_>,
    accounts: &HashMap<String, PartyAccount>,
    today: NaiveDate,
) -> Result<Rail, String> {
    let mut kinds = Vec::with_capacity(2);
    for (side, account_ref) in [("from", p.debtor), ("to", p.creditor)] {
        let account = accounts.get(account_ref);
        if let Some(reason) = problem(side, account_ref, account, p, today) {
            return Err(reason);
        }
        // problem() already refused a missing account.
        if let Some(a) = account {
            kinds.push(a.kind);
        }
    }
    let [debtor, creditor] = kinds[..] else {
        return Err("an account in the request doesn't exist".into());
    };
    let rail = Rail::between(debtor, creditor).ok_or_else(|| {
        format!(
            "a {} account can't pay a {} account (no cross-border payments)",
            debtor.label(),
            creditor.label()
        )
    })?;
    let max = rail.max_amount_minor();
    if p.amount_minor > max {
        return Err(format!(
            "{} payments can be at most {} {}",
            rail.label(),
            money::format_amount(max, p.currency),
            p.currency
        ));
    }
    Ok(rail)
}

/// Why `account_ref` can't be used on this side of an instruction, if it can't.
fn problem(
    side: &str,
    account_ref: &str,
    account: Option<&PartyAccount>,
    p: &Parties<'_>,
    today: NaiveDate,
) -> Option<String> {
    let Some(a) = account else {
        return Some(format!("{side} account {account_ref} doesn't exist"));
    };
    match a.status {
        AccountStatus::Frozen => return Some(format!("{side} account {account_ref} is frozen")),
        AccountStatus::Closed => return Some(format!("{side} account {account_ref} is closed")),
        AccountStatus::Active => {}
    }
    if a.kind != AccountKind::Card && a.currency != p.currency {
        return Some(format!(
            "{side} account {account_ref} is in {}, but the {} is in {}",
            a.currency, p.kind, p.currency
        ));
    }
    if let Some((month, year)) = a.card_expiry
        && card_expired(month, year, today)
    {
        return Some(format!("{side} card {account_ref} has expired"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use AccountKind::*;
    use AccountStatus::*;

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 26).unwrap()
    }

    fn account(kind: AccountKind, currency: &str, status: AccountStatus) -> PartyAccount {
        PartyAccount {
            kind,
            currency: currency.into(),
            status,
            card_expiry: (kind == Card).then_some((12, 2030)),
        }
    }

    fn run(
        debtor: PartyAccount,
        creditor: PartyAccount,
        currency: &str,
        amount_minor: i64,
    ) -> Result<Rail, String> {
        let accounts = HashMap::from([
            ("ACC-1".to_string(), debtor),
            ("ACC-2".to_string(), creditor),
        ]);
        let p = Parties {
            kind: InstructionKind::Transfer,
            currency,
            amount_minor,
            debtor: "ACC-1",
            creditor: "ACC-2",
        };
        evaluate(&p, &accounts, today())
    }

    #[test]
    fn picks_the_rail() {
        let us = || account(UsBank, "USD", Active);
        assert_eq!(run(us(), us(), "USD", 100), Ok(Rail::Ach));
        let uk = || account(UkBank, "GBP", Active);
        assert_eq!(run(uk(), uk(), "GBP", 100), Ok(Rail::Bacs));
        let eu = || account(EuBank, "EUR", Active);
        assert_eq!(run(eu(), eu(), "EUR", 100), Ok(Rail::Sepa));
        // Cards on either side, in any currency.
        assert_eq!(
            run(account(Card, "USD", Active), us(), "USD", 100),
            Ok(Rail::Card)
        );
        assert_eq!(
            run(eu(), account(Card, "USD", Active), "EUR", 100),
            Ok(Rail::Card)
        );
        assert_eq!(
            run(
                account(Card, "USD", Active),
                account(Card, "GBP", Active),
                "JPY",
                100
            ),
            Ok(Rail::Card)
        );
    }

    #[test]
    fn explains_each_problem() {
        let us = || account(UsBank, "USD", Active);
        let accounts = HashMap::from([("ACC-1".to_string(), us())]);
        let p = Parties {
            kind: InstructionKind::Transfer,
            currency: "USD",
            amount_minor: 100,
            debtor: "ACC-1",
            creditor: "ACC-2",
        };
        assert_eq!(
            evaluate(&p, &accounts, today()).unwrap_err(),
            "to account ACC-2 doesn't exist"
        );
        assert_eq!(
            run(us(), account(UsBank, "USD", Frozen), "USD", 100).unwrap_err(),
            "to account ACC-2 is frozen"
        );
        assert_eq!(
            run(account(UsBank, "USD", Closed), us(), "USD", 100).unwrap_err(),
            "from account ACC-1 is closed"
        );
        assert_eq!(
            run(us(), us(), "EUR", 100).unwrap_err(),
            "from account ACC-1 is in USD, but the transfer is in EUR"
        );
        let mut expired = account(Card, "USD", Active);
        expired.card_expiry = Some((10, 2026));
        assert_eq!(
            run(expired, us(), "USD", 100).unwrap_err(),
            "from card ACC-1 has expired"
        );
    }

    #[test]
    fn enforces_rail_limits() {
        let us = || account(UsBank, "USD", Active);
        assert!(run(us(), us(), "USD", 9_999_999_999).is_ok());
        assert_eq!(
            run(us(), us(), "USD", 10_000_000_000).unwrap_err(),
            "ACH payments can be at most 99,999,999.99 USD"
        );
    }
}
