//! The rule that ties instructions to accounts: both the debtor ("from") and creditor
//! ("to") accounts must exist, be active, and hold the instruction's currency.
//!
//! It's checked when an instruction is created and again when it's completed (an account
//! may have been frozen or closed in between). Failing or cancelling is always allowed.
//!
//! The accounts are read with `FOR SHARE` inside the caller's transaction: that locks
//! them against status changes until the transaction ends, so an account can't be
//! frozen or closed between the check and the insert/update.

use common::{accounts::AccountStatus, instructions::InstructionKind};
use sqlx::PgConnection;

use crate::error::AppError;

#[derive(sqlx::FromRow)]
struct AccountRow {
    number: String,
    currency: String,
    status: String,
}

/// What the check needs to know about an instruction.
pub struct Parties<'a> {
    pub kind: InstructionKind,
    pub currency: &'a str,
    pub debtor: &'a str,
    pub creditor: &'a str,
}

/// `Ok(None)` if both accounts are fine, `Ok(Some(reason))` if not (the reason is safe to
/// show users), or `Err` if the database failed.
pub async fn check(conn: &mut PgConnection, p: &Parties<'_>) -> Result<Option<String>, AppError> {
    // ORDER BY: always lock rows in the same order, so concurrent requests can't deadlock.
    let rows = sqlx::query_as::<_, AccountRow>(
        "SELECT number, currency, status FROM accounts
         WHERE number = ANY($1)
         ORDER BY number
         FOR SHARE",
    )
    .bind([p.debtor, p.creditor])
    .fetch_all(conn)
    .await?;

    for (side, number) in [("from", p.debtor), ("to", p.creditor)] {
        let account = match rows.iter().find(|r| r.number == number) {
            Some(r) => Some((
                r.currency.as_str(),
                r.status
                    .parse::<AccountStatus>()
                    .map_err(AppError::Internal)?,
            )),
            None => None,
        };
        if let Some(reason) = problem(side, number, account, p.currency, p.kind) {
            return Ok(Some(reason));
        }
    }
    Ok(None)
}

/// Why `number` can't be used on this side of an instruction, if it can't.
/// `account` is its (currency, status), or `None` if there's no such account.
fn problem(
    side: &str,
    number: &str,
    account: Option<(&str, AccountStatus)>,
    currency: &str,
    kind: InstructionKind,
) -> Option<String> {
    match account {
        None => Some(format!("{side} account {number} doesn't exist")),
        Some((_, AccountStatus::Frozen)) => Some(format!("{side} account {number} is frozen")),
        Some((_, AccountStatus::Closed)) => Some(format!("{side} account {number} is closed")),
        Some((held, AccountStatus::Active)) if held != currency => Some(format!(
            "{side} account {number} is in {held}, but the {kind} is in {currency}"
        )),
        Some((_, AccountStatus::Active)) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AccountStatus::*;

    fn p(account: Option<(&str, AccountStatus)>) -> Option<String> {
        problem("to", "ACC-2", account, "USD", InstructionKind::Transfer)
    }

    #[test]
    fn active_account_in_the_right_currency_is_fine() {
        assert_eq!(p(Some(("USD", Active))), None);
    }

    #[test]
    fn explains_each_problem() {
        assert_eq!(p(None).unwrap(), "to account ACC-2 doesn't exist");
        assert_eq!(
            p(Some(("USD", Frozen))).unwrap(),
            "to account ACC-2 is frozen"
        );
        assert_eq!(
            p(Some(("USD", Closed))).unwrap(),
            "to account ACC-2 is closed"
        );
        assert_eq!(
            p(Some(("EUR", Active))).unwrap(),
            "to account ACC-2 is in EUR, but the transfer is in USD"
        );
    }
}
