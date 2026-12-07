//! The rules that tie instructions to accounts: which pairs of accounts may move money,
//! and on which rail.
//!
//! The two accounts decide the rail. Every instruction involves at least one of the
//! Bank's own accounts (ACC-): the Bank never moves money between two outside accounts.
//!
//! | Debtor → Creditor          | Rail | |
//! |----------------------------|------|-|
//! | ACC → ACC                  | Book | posted on its payment date (`sending.rs`) |
//! | ACC → EXT at this Bank     | Book | into the deposit account with the payee's number (below) |
//! | ACC ↔ EXT US bank          | ACH  | pending, then a NACHA file |
//! | ACC → ACC credit card      | Book | posted on its date; bill payments only (EXT → it is refused) |
//! | ACC → BIL, biller with bank details | ACH | to the biller's bank account; bill payments only |
//! | ACC → BIL, biller with an address only | Check | a check mailed to it; bill payments only |
//! | ACC → EXT foreign, UK      | Bacs | through the correspondent, in GBP, at a quoted rate |
//! | ACC → EXT foreign, SEPA    | SEPA | through the correspondent, in EUR, at a quoted rate |
//! | ACC → EXT foreign, other   | Wire | through the correspondent, in the payee's currency |
//! | EXT foreign → anything     | —    | refused: foreign accounts only receive |
//! | EXT ↔ EXT, BIL as debtor   | —    | refused |
//! | a card (ACC or EXT) as debtor | — | refused: cards are only ever paid |
//! | anything → EXT card        | —    | refused: a card from elsewhere is a bill (BIL-) under its issuer |
//! | a certificate of deposit as debtor | — | refused: its money leaves only at maturity or by closing it |
//! | anything → a funded certificate of deposit | — | refused: it takes money in once, at opening |
//!
//! **Cards are bills.** A card is paid, never paid from. The Bank's own cards (ACC- credit
//! cards) are paid by book from Bill payments; a card issued elsewhere is added as a bill,
//! with its issuer as the biller and the card number as the customer number. The card
//! rail is kept only for the history of instructions made before that.
//!
//! **Someone at this Bank** is paid like anyone else: through an EXT- US bank account
//! (their payee entry) with this Bank's routing number. The Broker matches it to the
//! open deposit account with that number (by fingerprint) and books the money there at
//! once; with no such deposit, it's refused. Such a payee is never the paying side: that
//! would let anyone who knows a deposit's number take money from it.
//!
//! For a user (not an admin, not the Settlement app) both accounts must be their own:
//! anyone else's is refused as if it didn't exist, so a user can't learn which other
//! references are in use.
//!
//! Both accounts must also exist and be active (a bill's biller too: not retired), and the
//! amount must be within the rail's limit. (A card's expiry doesn't matter: what's owed on
//! an expired card can still be paid.) Book transfers, ACH and checks are in USD; Bacs,
//! SEPA and wires in the foreign account's currency (the quote converts from the ACC-
//! account's dollars, see `fx.rs`). Otherwise each account must hold the instruction's
//! currency.
//!
//! It's checked when an instruction is created and again when its transaction file is
//! about to be written (an account may have been frozen or closed in between). Once an
//! instruction is submitted, the bank's result (complete / fail) is always accepted.
//!
//! The accounts are read with `FOR SHARE` inside the caller's transaction: that locks
//! them against status changes until the transaction ends, so an account can't be
//! frozen or closed between the check and the insert/update.

use std::collections::HashMap;

use common::{
    accounts::{AccountFamily, AccountKind, AccountStatus, DORMANT_AFTER_MONTHS, ForeignScheme},
    billers::PaidBy,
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
    /// Foreign bank accounts only.
    pub scheme: Option<ForeignScheme>,
    /// Bills only: why their biller can't be paid right now, if it can't.
    pub payee_problem: Option<String>,
    /// Bills only: how their biller is paid.
    pub paid_by: Option<PaidBy>,
    /// Who it belongs to.
    pub owner: String,
    /// An EXT- US bank account at this Bank (its routing number): someone here.
    pub at_this_bank: bool,
    /// For such a payee: the deposit account with its number, if there is one.
    pub book: Option<BookPayee>,
    /// A certificate of deposit (a deposit on a certificate product).
    pub certificate: bool,
}

/// The deposit account a payee at this Bank is paid into.
#[derive(Debug, Clone)]
pub struct BookPayee {
    pub account_ref: String,
    pub owner: String,
    pub status: AccountStatus,
    /// A certificate of deposit: never paid this way.
    pub certificate: bool,
}

#[derive(sqlx::FromRow)]
struct AccountRow {
    account_ref: String,
    owner: String,
    /// Bank accounts: their fingerprint; external ones: the book fingerprint, if any.
    fingerprint: Option<Vec<u8>>,
    kind: String,
    currency: String,
    status: String,
    scheme: Option<String>,
    biller_id: Option<i64>,
    certificate: bool,
}

#[derive(sqlx::FromRow)]
struct BillerRow {
    id: i64,
    status: String,
    electronic: bool,
}

/// Load and lock (`FOR SHARE`) the accounts with these references, whatever their
/// family, plus the billers bills are paid to and the deposit accounts payees at this
/// Bank are paid into. Missing ones are simply absent from the map.
pub async fn load(
    conn: &mut PgConnection,
    refs: &[&str],
) -> Result<HashMap<String, PartyAccount>, AppError> {
    // Payees at this Bank: which deposits they'd be paid into. Read without a lock here;
    // the deposits are locked below with the other Bank accounts, keeping the order.
    let book_fingerprints: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT book_fingerprint FROM external_accounts
         WHERE account_ref = ANY($1) AND book_fingerprint IS NOT NULL",
    )
    .bind(refs)
    .fetch_all(&mut *conn)
    .await?;
    // Always lock in the same order (billing, billers, bank, external; by reference or
    // id within each), so concurrent requests can't deadlock.
    let bills = sqlx::query_as::<_, AccountRow>(
        "SELECT account_ref, owner, NULL::bytea AS fingerprint, 'biller' AS kind, currency, status,
                NULL::text AS scheme, biller_id, false AS certificate
         FROM billing_accounts
         WHERE account_ref = ANY($1)
         ORDER BY account_ref
         FOR SHARE",
    )
    .bind(refs)
    .fetch_all(&mut *conn)
    .await?;
    let biller_ids: Vec<i64> = bills.iter().filter_map(|b| b.biller_id).collect();
    let billers: HashMap<i64, BillerRow> = sqlx::query_as::<_, BillerRow>(
        "SELECT id, status, routing_number IS NOT NULL AS electronic
         FROM billers
         WHERE id = ANY($1)
         ORDER BY id
         FOR SHARE",
    )
    .bind(&biller_ids)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|b| (b.id, b))
    .collect();
    let bank = sqlx::query_as::<_, AccountRow>(
        "SELECT account_ref, owner, fingerprint, kind, currency, status,
                NULL::text AS scheme, NULL::bigint AS biller_id,
                EXISTS (SELECT 1 FROM certificates c
                        WHERE c.account_ref = bank_accounts.account_ref) AS certificate
         FROM bank_accounts
         WHERE account_ref = ANY($1) OR (kind = 'deposit' AND fingerprint = ANY($2))
         ORDER BY account_ref
         FOR SHARE",
    )
    .bind(refs)
    .bind(&book_fingerprints)
    .fetch_all(&mut *conn)
    .await?;
    // The deposits payees at this Bank match, by fingerprint.
    let deposits: HashMap<Vec<u8>, BookPayee> = bank
        .iter()
        .filter(|r| r.kind == AccountKind::Deposit.as_str())
        .filter_map(|r| {
            let status = r.status.parse().ok()?;
            Some((
                r.fingerprint.clone()?,
                BookPayee {
                    account_ref: r.account_ref.clone(),
                    owner: r.owner.clone(),
                    status,
                    certificate: r.certificate,
                },
            ))
        })
        .collect();
    let external = sqlx::query_as::<_, AccountRow>(
        "SELECT account_ref, owner, book_fingerprint AS fingerprint, kind, currency, status,
                scheme, NULL::bigint AS biller_id, false AS certificate
         FROM external_accounts
         WHERE account_ref = ANY($1)
         ORDER BY account_ref
         FOR SHARE",
    )
    .bind(refs)
    .fetch_all(&mut *conn)
    .await?;

    let mut out = HashMap::new();
    // Only the Bank accounts asked for: a matched deposit is reached through its payee.
    let asked = bank
        .into_iter()
        .filter(|r| refs.contains(&r.account_ref.as_str()));
    for r in asked {
        let (account_ref, account) = party(r, None)?;
        out.insert(account_ref, account);
    }
    for r in external {
        let book_fingerprint = r.fingerprint.clone();
        let (account_ref, mut account) = party(r, None)?;
        if let Some(fp) = book_fingerprint {
            account.at_this_bank = true;
            account.book = deposits.get(&fp).cloned();
        }
        out.insert(account_ref, account);
    }
    for r in bills {
        let biller = r.biller_id.and_then(|id| billers.get(&id));
        let (problem, paid_by) = match biller {
            None => (Some("its biller isn't in the directory".to_string()), None),
            Some(b) if b.status != "active" => (
                Some(format!("its biller (biller {}) is retired", b.id)),
                None,
            ),
            Some(b) if b.electronic => (None, Some(PaidBy::Ach)),
            Some(_) => (None, Some(PaidBy::Check)),
        };
        let (account_ref, mut account) = party(r, problem)?;
        account.paid_by = paid_by;
        out.insert(account_ref, account);
    }
    Ok(out)
}

fn party(r: AccountRow, payee_problem: Option<String>) -> Result<(String, PartyAccount), AppError> {
    let scheme = r
        .scheme
        .map(|s| s.parse().map_err(AppError::Internal))
        .transpose()?;
    Ok((
        r.account_ref,
        PartyAccount {
            kind: r.kind.parse().map_err(AppError::Internal)?,
            currency: r.currency,
            status: r.status.parse().map_err(AppError::Internal)?,
            scheme,
            payee_problem,
            paid_by: None,
            owner: r.owner,
            at_this_bank: false,
            book: None,
            certificate: r.certificate,
        },
    ))
}

/// Whose money it ends up as on the receiving side: the matched deposit's owner for a
/// payee at this Bank, the account's own otherwise.
fn receiving_owner(a: &PartyAccount) -> &str {
    a.book.as_ref().map_or(&a.owner, |b| &b.owner)
}

/// What `/v1/instructions` makes of an instruction between these accounts: a transfer
/// when the money stays with one person, a payment otherwise. (Missing accounts make a
/// payment, which `evaluate` then refuses.)
pub fn derived_kind(
    accounts: &HashMap<String, PartyAccount>,
    debtor: &str,
    creditor: &str,
) -> InstructionKind {
    match (accounts.get(debtor), accounts.get(creditor)) {
        (Some(d), Some(c)) if d.owner == receiving_owner(c) => InstructionKind::Transfer,
        _ => InstructionKind::Payment,
    }
}

/// The deposit account a book payment to `creditor` (a payee at this Bank) goes into.
pub fn book_account(accounts: &HashMap<String, PartyAccount>, creditor: &str) -> Option<String> {
    accounts
        .get(creditor)
        .filter(|c| c.at_this_bank)
        .and_then(|c| c.book.as_ref())
        .map(|b| b.account_ref.clone())
}

/// What the check needs to know about an instruction.
pub struct Parties<'a> {
    pub kind: InstructionKind,
    pub currency: &'a str,
    pub amount_minor: i64,
    pub debtor: &'a str,
    pub creditor: &'a str,
    /// A user's instruction: both accounts must be this person's. None for an admin or
    /// the Settlement app (any accounts).
    pub only_owner: Option<&'a str>,
}

/// Load the two accounts and check them. `Ok(Ok(rail))` if they're fine,
/// `Ok(Err(reason))` if not (the reason is safe to show users), or `Err` if the database
/// failed.
pub async fn check(
    conn: &mut PgConnection,
    p: &Parties<'_>,
) -> Result<Result<Rail, String>, AppError> {
    let accounts = load(conn, &[p.debtor, p.creditor]).await?;
    Ok(evaluate(p, &accounts))
}

/// The rules themselves, on accounts already loaded.
pub fn evaluate(p: &Parties<'_>, accounts: &HashMap<String, PartyAccount>) -> Result<Rail, String> {
    let mut sides = Vec::with_capacity(2);
    for (side, account_ref) in [("from", p.debtor), ("to", p.creditor)] {
        let account = accounts.get(account_ref);
        // Someone else's account is, to a user, one that isn't there: the same answer
        // either way, before anything about it (its status) is said.
        if let Some(owner) = p.only_owner
            && account.is_none_or(|a| a.owner != owner)
        {
            return Err(format!("{side} account {account_ref} isn't one of yours"));
        }
        if let Some(reason) = problem(side, account_ref, account) {
            return Err(reason);
        }
        if let Some(a) = account {
            sides.push(a);
        }
    }
    let [debtor, creditor] = sides[..] else {
        return Err("an account in the request doesn't exist".into());
    };
    if debtor.kind.is_card() {
        return Err(format!(
            "{} is a card: cards are only ever paid, never paid from",
            p.debtor
        ));
    }
    if debtor.at_this_bank {
        return Err(format!(
            "{} is a payee at this Bank: payees are only paid, never paid from",
            p.debtor
        ));
    }
    if debtor.certificate {
        return Err(format!(
            "{} is a certificate of deposit: its money leaves only when it matures, or by \
             closing it early",
            p.debtor
        ));
    }
    if creditor.certificate && creditor.status != AccountStatus::PendingFunding {
        return Err(format!(
            "{} is a certificate of deposit: it takes money in only once, when it opens",
            p.creditor
        ));
    }
    if creditor
        .book
        .as_ref()
        .is_some_and(|b| b.account_ref == p.debtor)
    {
        return Err(format!(
            "{} is the account it's paid from: choose another payee",
            p.creditor
        ));
    }
    let rail = rail(p, debtor, creditor)?;

    // Bill payments are exactly the instructions that pay a bill: a biller, or one of the
    // Bank's own credit cards.
    let to_bill = matches!(creditor.kind, AccountKind::Biller | AccountKind::CreditCard);
    if p.kind == InstructionKind::BillPayment && !to_bill {
        return Err(format!(
            "a bill payment must go to a bill (BIL-) or one of the Bank's credit cards, not {}",
            p.creditor
        ));
    }
    if p.kind != InstructionKind::BillPayment && to_bill {
        let what = if creditor.kind == AccountKind::Biller {
            "a biller"
        } else {
            "a credit card"
        };
        return Err(format!(
            "{} is {what}: pay it with a bill payment",
            p.creditor
        ));
    }

    match rail {
        Rail::Book | Rail::Ach | Rail::Check if p.currency != "USD" => {
            return Err(format!(
                "{} payments are in USD, not {}",
                rail.label(),
                p.currency
            ));
        }
        _ => {}
    }
    for (side, account_ref, a) in [("from", p.debtor, debtor), ("to", p.creditor, creditor)] {
        // Payments abroad are converted: the ACC- account pays in its own currency.
        let paid_from_our_own = side == "from" && crate::fx::is_foreign(rail);
        if !paid_from_our_own && a.currency != p.currency {
            return Err(format!(
                "{side} account {account_ref} is in {}, but the {} is in {}",
                a.currency,
                p.kind.label(),
                p.currency
            ));
        }
    }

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

/// The rail between two accounts that are both fine on their own.
fn rail(p: &Parties<'_>, debtor: &PartyAccount, creditor: &PartyAccount) -> Result<Rail, String> {
    use AccountFamily::*;
    use AccountKind::*;
    match (debtor.kind, creditor.kind) {
        (Biller, _) => Err(format!("{} is a biller: billers only receive bill payments", p.debtor)),
        (ForeignBank, _) => Err(format!(
            "{} is a foreign account: foreign accounts only receive money",
            p.debtor
        )),
        // Electronically once the biller has bank details; until then, by check.
        (d, Biller) if d.family() == Bank => Ok(match creditor.paid_by {
            Some(PaidBy::Ach) => Rail::Ach,
            _ => Rail::Check,
        }),
        (_, Biller) => Err("only the Bank's own accounts (ACC-) can pay a biller".into()),
        (d, CreditCard) if d.family() != Bank => Err(format!(
            "{} is one of the Bank's credit cards: pay it from one of your deposit accounts (ACC-)",
            p.creditor
        )),
        (_, Card) => Err(format!(
            "{} is a card issued elsewhere: cards are bills now, so add it under Bills with its issuer as the biller",
            p.creditor
        )),
        (d, c) if d.family() == Bank && c.family() == Bank => Ok(Rail::Book),
        (d, c) if d.family() == External && c.family() == External => Err(
            "the Bank doesn't move money between two outside accounts: one side must be one of its own (ACC-)"
                .into(),
        ),
        // From here on, one side is ACC- and the other EXT-: the outside one decides.
        // Someone at this Bank: by book, into their open deposit account. A frozen or
        // closed one reads like none, so the payer learns nothing about it.
        (_, UsBank) if creditor.at_this_bank => match &creditor.book {
            // A dormant deposit still takes money in.
            // A certificate of deposit is never paid this way.
            Some(b)
                if matches!(b.status, AccountStatus::Active | AccountStatus::Dormant)
                    && !b.certificate =>
            {
                Ok(Rail::Book)
            }
            _ => Err(format!(
                "{} has this Bank's routing number, but no open account here has that number",
                p.creditor
            )),
        },
        (UsBank, _) | (_, UsBank) => Ok(Rail::Ach),
        (_, ForeignBank) => match creditor.scheme {
            Some(ForeignScheme::Bacs) => Ok(Rail::Bacs),
            Some(ForeignScheme::Sepa) => Ok(Rail::Sepa),
            Some(ForeignScheme::Wire) => Ok(Rail::Wire),
            None => Err(format!("{} has no payment scheme", p.creditor)),
        },
        (d, c) => Err(format!("a {} account can't pay a {} account", d.label(), c.label())),
    }
}

/// Why `account_ref` can't be used on this side of an instruction, if it can't.
fn problem(side: &str, account_ref: &str, account: Option<&PartyAccount>) -> Option<String> {
    let Some(a) = account else {
        return Some(format!("{side} account {account_ref} doesn't exist"));
    };
    match a.status {
        AccountStatus::Frozen => return Some(format!("{side} account {account_ref} is frozen")),
        AccountStatus::Closed => return Some(format!("{side} account {account_ref} is closed")),
        // A new deposit waiting for its opening deposit takes money, but pays none out.
        AccountStatus::PendingFunding if side == "from" => {
            return Some(format!(
                "{side} account {account_ref} is waiting for its opening deposit: it can \
                 receive money, but not pay any out yet"
            ));
        }
        // A dormant deposit takes money too, but pays none out until its owner reactivates it.
        AccountStatus::Dormant if side == "from" => {
            return Some(format!(
                "{side} account {account_ref} is dormant (unused for {DORMANT_AFTER_MONTHS} months): its owner must reactivate it before it can pay anything out"
            ));
        }
        AccountStatus::PendingFunding | AccountStatus::Active | AccountStatus::Dormant => {}
    }
    if let Some(why) = &a.payee_problem {
        return Some(format!("bill {account_ref} can't be paid: {why}"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use AccountKind::*;
    use AccountStatus::*;

    fn account(kind: AccountKind, currency: &str, status: AccountStatus) -> PartyAccount {
        PartyAccount {
            kind,
            currency: currency.into(),
            status,
            scheme: None,
            payee_problem: None,
            paid_by: None,
            owner: "alice".into(),
            at_this_bank: false,
            book: None,
            certificate: false,
        }
    }

    fn foreign(scheme: ForeignScheme, currency: &str) -> PartyAccount {
        PartyAccount {
            scheme: Some(scheme),
            ..account(ForeignBank, currency, Active)
        }
    }

    fn deposit() -> PartyAccount {
        account(Deposit, "USD", Active)
    }

    fn run_kind(
        kind: InstructionKind,
        debtor: PartyAccount,
        creditor: PartyAccount,
        currency: &str,
        amount_minor: i64,
    ) -> Result<Rail, String> {
        let accounts = HashMap::from([("A-1".to_string(), debtor), ("A-2".to_string(), creditor)]);
        let p = Parties {
            kind,
            currency,
            amount_minor,
            debtor: "A-1",
            creditor: "A-2",
            only_owner: None,
        };
        evaluate(&p, &accounts)
    }

    fn run(debtor: PartyAccount, creditor: PartyAccount, currency: &str) -> Result<Rail, String> {
        run_kind(InstructionKind::Transfer, debtor, creditor, currency, 100)
    }

    #[test]
    fn picks_the_rail() {
        let us = || account(UsBank, "USD", Active);
        assert_eq!(run(deposit(), deposit(), "USD"), Ok(Rail::Book));
        assert_eq!(
            run_kind(
                InstructionKind::BillPayment,
                deposit(),
                account(CreditCard, "USD", Active),
                "USD",
                100
            ),
            Ok(Rail::Book),
            "the Bank's own card is paid by book, as a bill"
        );
        assert_eq!(run(deposit(), us(), "USD"), Ok(Rail::Ach));
        assert_eq!(
            run(us(), deposit(), "USD"),
            Ok(Rail::Ach),
            "pulls from a US bank too"
        );
        assert_eq!(
            run(deposit(), foreign(ForeignScheme::Bacs, "GBP"), "GBP"),
            Ok(Rail::Bacs)
        );
        assert_eq!(
            run(deposit(), foreign(ForeignScheme::Sepa, "EUR"), "EUR"),
            Ok(Rail::Sepa)
        );
        assert_eq!(
            run(deposit(), foreign(ForeignScheme::Wire, "JPY"), "JPY"),
            Ok(Rail::Wire),
            "the deposit's dollars are converted: its currency needn't match"
        );
        let bill = |paid_by| PartyAccount {
            paid_by: Some(paid_by),
            ..account(Biller, "USD", Active)
        };
        assert_eq!(
            run_kind(
                InstructionKind::BillPayment,
                deposit(),
                bill(PaidBy::Ach),
                "USD",
                100
            ),
            Ok(Rail::Ach)
        );
        assert_eq!(
            run_kind(
                InstructionKind::BillPayment,
                deposit(),
                bill(PaidBy::Check),
                "USD",
                100
            ),
            Ok(Rail::Check),
            "a biller with only an address is paid by check"
        );
        assert!(
            run_kind(
                InstructionKind::BillPayment,
                deposit(),
                bill(PaidBy::Check),
                "USD",
                100_000_000
            )
            .unwrap_err()
            .contains("Check payments can be at most"),
        );
        assert!(
            run_kind(
                InstructionKind::BillPayment,
                deposit(),
                bill(PaidBy::Check),
                "EUR",
                100
            )
            .is_err(),
            "checks are in dollars"
        );
    }

    #[test]
    fn refuses_what_the_bank_does_not_do() {
        let us = || account(UsBank, "USD", Active);
        let card = || account(Card, "USD", Active);
        let biller = || account(Biller, "USD", Active);
        for (d, c, why) in [
            (us(), us(), "two outside accounts"),
            (us(), card(), "add it under Bills"),
            (
                foreign(ForeignScheme::Bacs, "GBP"),
                deposit(),
                "only receive",
            ),
            (biller(), deposit(), "billers only receive"),
        ] {
            let e = run(d, c, "USD").unwrap_err();
            assert!(e.contains(why), "{e}");
        }
        // A wire to a foreign account isn't refused: it goes by the correspondent, but a
        // wire account still can't pay anyone.
        let e = run(foreign(ForeignScheme::Wire, "JPY"), deposit(), "JPY").unwrap_err();
        assert!(e.contains("only receive"), "{e}");
        let e = run_kind(InstructionKind::BillPayment, us(), biller(), "USD", 100).unwrap_err();
        assert!(e.contains("ACC-"), "{e}");
        let e = run(deposit(), biller(), "USD").unwrap_err();
        assert!(e.contains("bill payment"), "{e}");
        let e = run_kind(
            InstructionKind::BillPayment,
            deposit(),
            deposit(),
            "USD",
            100,
        )
        .unwrap_err();
        assert!(e.contains("must go to a bill"), "{e}");
    }

    #[test]
    fn cards_are_only_ever_paid() {
        let credit_card = || account(CreditCard, "USD", Active);
        let card = || account(Card, "USD", Active);
        // Neither kind of card pays anything, under any kind of instruction.
        for kind in InstructionKind::ALL {
            for (d, c) in [
                (credit_card(), deposit()),
                (card(), deposit()),
                (credit_card(), account(Biller, "USD", Active)),
            ] {
                let e = run_kind(kind, d, c, "USD", 100).unwrap_err();
                assert!(e.contains("cards are only ever paid"), "{kind}: {e}");
            }
        }
        // A card issued elsewhere is never paid as an EXT- account: it's a bill now.
        for kind in InstructionKind::ALL {
            let e = run_kind(kind, deposit(), card(), "USD", 100).unwrap_err();
            assert!(e.contains("add it under Bills"), "{kind}: {e}");
        }
        // The Bank's own card is paid as a bill, and only as one.
        for kind in [
            InstructionKind::Payment,
            InstructionKind::Transfer,
            InstructionKind::Disbursement,
        ] {
            let e = run_kind(kind, deposit(), credit_card(), "USD", 100).unwrap_err();
            assert_eq!(e, "A-2 is a credit card: pay it with a bill payment");
        }
        // Only from the Bank's own accounts: never pulled from another bank by ACH.
        let e = run_kind(
            InstructionKind::BillPayment,
            account(UsBank, "USD", Active),
            credit_card(),
            "USD",
            100,
        )
        .unwrap_err();
        assert!(
            e.contains("pay it from one of your deposit accounts"),
            "{e}"
        );
        // What's owed on an expired card can still be paid; a closed one can't be.
        assert_eq!(
            run_kind(
                InstructionKind::BillPayment,
                deposit(),
                account(CreditCard, "USD", Closed),
                "USD",
                100
            )
            .unwrap_err(),
            "to account A-2 is closed"
        );
    }

    #[test]
    fn currencies() {
        assert_eq!(
            run(deposit(), deposit(), "EUR").unwrap_err(),
            "Book payments are in USD, not EUR"
        );
        assert_eq!(
            run(deposit(), account(UsBank, "USD", Active), "GBP").unwrap_err(),
            "ACH payments are in USD, not GBP"
        );
        // Bacs: the creditor's currency; the Bank pays from its own GBP account.
        assert!(run(deposit(), foreign(ForeignScheme::Bacs, "GBP"), "USD").is_err());
        assert_eq!(
            run(deposit(), foreign(ForeignScheme::Bacs, "GBP"), "EUR").unwrap_err(),
            "to account A-2 is in GBP, but the transfer is in EUR"
        );
    }

    #[test]
    fn users_only_use_their_own_accounts() {
        let bobs = PartyAccount {
            owner: "bob".into(),
            ..account(Deposit, "USD", Frozen)
        };
        let accounts = HashMap::from([("A-1".to_string(), deposit()), ("A-2".to_string(), bobs)]);
        let p = |only_owner, creditor| Parties {
            kind: InstructionKind::Transfer,
            currency: "USD",
            amount_minor: 100,
            debtor: "A-1",
            creditor,
            only_owner,
        };
        // Bob's account (frozen, but that isn't said) and one that doesn't exist read the same.
        assert_eq!(
            evaluate(&p(Some("alice"), "A-2"), &accounts).unwrap_err(),
            "to account A-2 isn't one of yours"
        );
        assert_eq!(
            evaluate(&p(Some("alice"), "A-9"), &accounts).unwrap_err(),
            "to account A-9 isn't one of yours"
        );
        assert_eq!(
            evaluate(&p(Some("bob"), "A-2"), &accounts).unwrap_err(),
            "from account A-1 isn't one of yours"
        );
        // An admin (no owner to keep to) gets the real reason.
        assert_eq!(
            evaluate(&p(None, "A-2"), &accounts).unwrap_err(),
            "to account A-2 is frozen"
        );
    }

    #[test]
    fn explains_each_problem() {
        let accounts = HashMap::from([("A-1".to_string(), deposit())]);
        let p = Parties {
            kind: InstructionKind::Transfer,
            currency: "USD",
            amount_minor: 100,
            debtor: "A-1",
            creditor: "A-2",
            only_owner: None,
        };
        assert_eq!(
            evaluate(&p, &accounts).unwrap_err(),
            "to account A-2 doesn't exist"
        );
        assert_eq!(
            run(deposit(), account(Deposit, "USD", Frozen), "USD").unwrap_err(),
            "to account A-2 is frozen"
        );
        assert_eq!(
            run(account(Deposit, "USD", Closed), deposit(), "USD").unwrap_err(),
            "from account A-1 is closed"
        );
        let mut biller = account(Biller, "USD", Active);
        biller.payee_problem = Some("its biller (biller 3) is retired".into());
        assert_eq!(
            run_kind(InstructionKind::BillPayment, deposit(), biller, "USD", 100).unwrap_err(),
            "bill A-2 can't be paid: its biller (biller 3) is retired"
        );
    }

    #[test]
    fn enforces_rail_limits() {
        let us = || account(UsBank, "USD", Active);
        assert!(
            run_kind(
                InstructionKind::Payment,
                deposit(),
                us(),
                "USD",
                9_999_999_999
            )
            .is_ok()
        );
        assert_eq!(
            run_kind(
                InstructionKind::Payment,
                deposit(),
                us(),
                "USD",
                10_000_000_000
            )
            .unwrap_err(),
            "ACH payments can be at most 99,999,999.99 USD"
        );
    }
}

#[cfg(test)]
mod book_payees {
    use super::*;
    use AccountKind::*;
    use AccountStatus::*;

    fn acct(kind: AccountKind, owner: &str) -> PartyAccount {
        PartyAccount {
            kind,
            currency: "USD".into(),
            status: Active,
            scheme: None,
            payee_problem: None,
            paid_by: None,
            owner: owner.into(),
            at_this_bank: false,
            book: None,
            certificate: false,
        }
    }

    fn payee(owner: &str, into: Option<(&str, &str, AccountStatus)>) -> PartyAccount {
        PartyAccount {
            at_this_bank: true,
            book: into.map(|(r, o, status)| BookPayee {
                account_ref: r.into(),
                owner: o.into(),
                status,
                certificate: false,
            }),
            ..acct(UsBank, owner)
        }
    }

    #[test]
    fn a_certificate_pays_nothing_out_and_takes_money_in_once() {
        let cd = |status| PartyAccount {
            certificate: true,
            status,
            ..acct(Deposit, "bob")
        };
        let checking = acct(Deposit, "bob");
        let out = eval(cd(Active), checking.clone()).unwrap_err();
        assert!(out.contains("certificate of deposit"), "{out}");
        // Waiting for its opening deposit: that's taken.
        assert_eq!(eval(checking.clone(), cd(PendingFunding)), Ok(Rail::Book));
        // Once funded: nothing more.
        let more = eval(checking.clone(), cd(Active)).unwrap_err();
        assert!(more.contains("only once"), "{more}");
        // Nor through a payee with its number.
        let mut to_cd = payee("bob", Some(("ACC-00000009", "bob", Active)));
        if let Some(b) = to_cd.book.as_mut() {
            b.certificate = true;
        }
        assert!(eval(checking, to_cd).is_err());
    }

    fn eval(debtor: PartyAccount, creditor: PartyAccount) -> Result<Rail, String> {
        let accounts = HashMap::from([("D".to_string(), debtor), ("C".to_string(), creditor)]);
        let kind = derived_kind(&accounts, "D", "C");
        evaluate(
            &Parties {
                kind,
                currency: "USD",
                amount_minor: 100,
                debtor: "D",
                creditor: "C",
                only_owner: Some("bob"),
            },
            &accounts,
        )
    }

    #[test]
    fn someone_here_is_paid_by_book_into_their_open_deposit() {
        assert_eq!(
            eval(
                acct(Deposit, "bob"),
                payee("bob", Some(("ACC-9", "carol", Active)))
            ),
            Ok(Rail::Book)
        );
        for gone in [
            None,
            Some(("ACC-9", "carol", Frozen)),
            Some(("ACC-9", "carol", Closed)),
        ] {
            let err = eval(acct(Deposit, "bob"), payee("bob", gone)).unwrap_err();
            assert!(err.contains("no open account here"), "{err}");
            assert!(!err.contains("ACC-9"), "never names the deposit: {err}");
        }
    }

    #[test]
    fn a_payee_here_is_never_paid_from() {
        let err = eval(
            payee("bob", Some(("ACC-9", "carol", Active))),
            acct(Deposit, "bob"),
        )
        .unwrap_err();
        assert!(err.contains("never paid from"), "{err}");
    }

    #[test]
    fn nor_paid_from_the_account_it_matches() {
        let accounts = HashMap::from([
            ("ACC-9".to_string(), acct(Deposit, "bob")),
            (
                "C".to_string(),
                payee("bob", Some(("ACC-9", "bob", Active))),
            ),
        ]);
        let p = Parties {
            kind: InstructionKind::Transfer,
            currency: "USD",
            amount_minor: 100,
            debtor: "ACC-9",
            creditor: "C",
            only_owner: Some("bob"),
        };
        assert!(evaluate(&p, &accounts).unwrap_err().contains("paid from"));
    }

    #[test]
    fn the_kind_follows_whose_money_it_becomes() {
        let to = |owner: &str| {
            HashMap::from([
                ("D".to_string(), acct(Deposit, "bob")),
                (
                    "C".to_string(),
                    payee("bob", Some(("ACC-9", owner, Active))),
                ),
            ])
        };
        assert_eq!(
            derived_kind(&to("bob"), "D", "C"),
            InstructionKind::Transfer
        );
        assert_eq!(
            derived_kind(&to("carol"), "D", "C"),
            InstructionKind::Payment
        );
        let own = HashMap::from([
            ("D".to_string(), acct(Deposit, "bob")),
            ("C".to_string(), acct(Deposit, "bob")),
        ]);
        assert_eq!(derived_kind(&own, "D", "C"), InstructionKind::Transfer);
        assert_eq!(derived_kind(&own, "D", "missing"), InstructionKind::Payment);
        assert_eq!(book_account(&to("carol"), "C").as_deref(), Some("ACC-9"));
        assert_eq!(book_account(&own, "C"), None);
    }
}
