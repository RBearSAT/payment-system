//! Admins' lists of accounts, grouped by owner (phase 9): Accounts, External accounts
//! and My bills put each person's rows together, under a heading with how many there
//! are and, for the Bank's own accounts, what they hold and owe. A user's list is only
//! ever their own, so it isn't grouped.

use std::collections::BTreeMap;

use crate::{
    accounts::{Account, AccountKind},
    money::format_amount,
};

/// The heading over one owner's rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerHead {
    pub owner: String,
    /// "3 accounts", "1 bill".
    pub count: String,
    /// The Bank's accounts: "Balance 12,000.00 USD · owed 300.00 USD"; else "".
    pub totals: String,
}

/// `accounts`, each owner's together (owners by name, ignoring case; within one, the
/// order they came in), each owner's first row carrying its heading. `noun` names one
/// row ("account", "bill").
pub fn group(accounts: Vec<Account>, noun: &str) -> Vec<(Option<OwnerHead>, Account)> {
    let mut accounts = accounts;
    accounts.sort_by_cached_key(|a| (a.owner.to_lowercase(), a.owner.clone()));
    let mut out = Vec::with_capacity(accounts.len());
    let mut i = 0;
    while i < accounts.len() {
        let owner = accounts[i].owner.clone();
        let n = accounts[i..]
            .iter()
            .take_while(|a| a.owner == owner)
            .count();
        let head = OwnerHead {
            count: format!("{n} {noun}{}", if n == 1 { "" } else { "s" }),
            totals: totals(&accounts[i..i + n]),
            owner,
        };
        for (j, a) in accounts[i..i + n].iter().enumerate() {
            out.push(((j == 0).then(|| head.clone()), a.clone()));
        }
        i += n;
    }
    out
}

/// What one owner's deposits hold and cards owe, per currency; "" if they have neither.
fn totals(accounts: &[Account]) -> String {
    let mut held: BTreeMap<&str, i64> = BTreeMap::new();
    let mut owed: BTreeMap<&str, i64> = BTreeMap::new();
    for a in accounts {
        match a.kind {
            AccountKind::Deposit => {
                *held.entry(&a.currency).or_default() += a.balance_minor.unwrap_or(0);
            }
            AccountKind::CreditCard => {
                *owed.entry(&a.currency).or_default() += a.owed_minor().unwrap_or(0);
            }
            _ => {}
        }
    }
    let list = |m: &BTreeMap<&str, i64>| {
        m.iter()
            .map(|(c, v)| format!("{} {c}", format_amount(*v, c)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match (held.is_empty(), owed.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!("Balance {}", list(&held)),
        (true, false) => format!("Owed {}", list(&owed)),
        (false, false) => format!("Balance {} · owed {}", list(&held), list(&owed)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(owner: &str, kind: AccountKind, balance: i64) -> Account {
        let mut a: Account = serde_json::from_value(serde_json::json!({
            "id": 1, "account_ref": format!("ACC-{owner}-{balance}"), "name": owner,
            "currency": "USD", "status": "active", "kind": kind.as_str(),
            "details": {"number_masked": "XXXX0001"},
            "created_at": "2026-11-28T00:00:00Z", "updated_at": "2026-11-28T00:00:00Z",
            "owner": owner
        }))
        .unwrap();
        a.balance_minor = Some(balance);
        a
    }

    #[test]
    fn groups_by_owner_with_totals() {
        let rows = group(
            vec![
                acct("bob", AccountKind::Deposit, 100),
                acct("Alice", AccountKind::Deposit, 100_000),
                acct("bob", AccountKind::CreditCard, -250),
                acct("alice", AccountKind::Deposit, 5),
                acct("bob", AccountKind::Deposit, 200),
            ],
            "account",
        );
        let owners: Vec<&str> = rows.iter().map(|(_, a)| a.owner.as_str()).collect();
        assert_eq!(owners, ["Alice", "alice", "bob", "bob", "bob"]);
        let heads: Vec<_> = rows.iter().filter_map(|(h, _)| h.clone()).collect();
        assert_eq!(heads.len(), 3);
        assert_eq!(heads[2].owner, "bob");
        assert_eq!(heads[2].count, "3 accounts");
        assert_eq!(heads[2].totals, "Balance 3.00 USD · owed 2.50 USD");
        assert_eq!(heads[0].count, "1 account");
        assert_eq!(heads[0].totals, "Balance 1,000.00 USD");
        assert_eq!(heads[1].totals, "Balance 0.05 USD");
        // Within one owner, the order they came in (newest first from the Broker).
        let bobs: Vec<i64> = rows[2..]
            .iter()
            .map(|(_, a)| a.balance_minor.unwrap())
            .collect();
        assert_eq!(bobs, [100, -250, 200]);
    }

    #[test]
    fn others_have_no_totals() {
        let rows = group(vec![acct("bob", AccountKind::UsBank, 0)], "account");
        assert_eq!(rows[0].0.as_ref().unwrap().totals, "");
    }
}
