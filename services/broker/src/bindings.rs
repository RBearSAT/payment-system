//! Bindings: keyed MACs (`BINDING_KEY`) over what a transaction file is made from, so
//! that writing to the database alone can't change where money goes.
//!
//! - Each account's **party** (its settlement details as the Settlement app gets them,
//!   a bill's biller included: [`common::settlement::party_binding_input`]) is bound in
//!   `party_bindings`, made again whenever any of it legitimately changes: an account
//!   opened, a biller changed or merged, a number sealed again.
//! - Each **instruction**'s parties, amount, currency, rail and rate
//!   ([`common::settlement::instruction_binding_input`]) are bound in its `binding`
//!   column, made again when its rail changes (a biller got bank details).
//!
//! A claim leaves out (pending, for an admin to look into) any instruction whose
//! bindings don't check, and the Settlement app checks them again before it writes the
//! file. Bindings are only ever made from what's just been written, read back from the
//! database in the same transaction, so they match what a claim reads.
//!
//! Everything from before bindings is bound once, at the first start ([`backfill`]),
//! recorded in `binding_backfills`, which the Broker's role can add to but not change:
//! a missing binding later is a failure, never bound afresh. During a change of key
//! (`BINDING_KEY_OLD`), [`rebind_retired`] makes each binding again with the new key,
//! but only one that checks with the old.

use std::collections::HashMap;

use common::{
    accounts::AccountKind,
    billers::MailingAddress,
    instructions::Instruction,
    settlement::{
        CheckPayee, INSTRUCTION_BINDING, PARTY_BINDING, SettlementParty, instruction_binding_input,
        party_binding_input,
    },
};
use sealing::{Binder, Bound};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};

use crate::{
    accounts::{self, PUBLIC_COLUMNS},
    error::AppError,
    instructions,
};

/// Which backfill [`backfill`] does (a row in `binding_backfills`).
const BACKFILL_VERSION: i32 = 1;
/// Postgres advisory-lock key, so only one Broker binds at start.
const BIND_LOCK: i64 = 0xB1_4D_1A_65;

#[derive(sqlx::FromRow)]
struct SealedRow {
    #[sqlx(flatten)]
    account: accounts::Row,
    sealed_ref: String,
    number_sealed: Vec<u8>,
    customer_number_sealed: Option<Vec<u8>>,
    payee_routing_number: Option<String>,
    payee_account_type: Option<String>,
    payee_name: Option<String>,
    payee_line1: Option<String>,
    payee_line2: Option<String>,
    payee_city: Option<String>,
    payee_state: Option<String>,
    payee_postal_code: Option<String>,
}

/// Each account's settlement party (still sealed: the Broker can't open a number), by
/// reference. `None`: every account.
pub async fn parties(
    conn: &mut PgConnection,
    refs: Option<&[&str]>,
) -> Result<HashMap<String, SettlementParty>, AppError> {
    let rows = sqlx::query_as::<_, SealedRow>(AssertSqlSafe(format!(
        "SELECT {PUBLIC_COLUMNS}, sealed_ref, number_sealed, customer_number_sealed,
                payee_routing_number, payee_account_type, payee_name, payee_line1,
                payee_line2, payee_city, payee_state, payee_postal_code
         FROM account_directory JOIN account_seals USING (account_ref)
         WHERE $1::text[] IS NULL OR account_ref = ANY($1)"
    )))
    .bind(refs)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = HashMap::with_capacity(rows.len());
    for row in rows {
        let mut account = row.account.into_account()?;
        // A bill is paid to its biller: by ACH into the biller's bank account (the file
        // needs its routing number and type; its number is the sealed one), or by a check
        // made out to its name and mailed to its address.
        let mut payee = None;
        if account.kind == AccountKind::Biller {
            account.details.routing_number = row.payee_routing_number;
            account.details.account_type = row
                .payee_account_type
                .map(|t| t.parse().map_err(AppError::Internal))
                .transpose()?;
            if let (Some(name), Some(line1), Some(city), Some(state), Some(postal_code)) = (
                row.payee_name,
                row.payee_line1,
                row.payee_city,
                row.payee_state,
                row.payee_postal_code,
            ) {
                payee = Some(CheckPayee {
                    name,
                    address: MailingAddress {
                        line1,
                        line2: row.payee_line2.unwrap_or_default(),
                        city,
                        state,
                        postal_code,
                    },
                });
            }
        }
        out.insert(
            account.account_ref.clone(),
            SettlementParty {
                account_ref: account.account_ref,
                name: account.name,
                kind: account.kind,
                details: account.details,
                number_sealed: sealing::to_base64(&row.number_sealed),
                sealed_ref: row.sealed_ref,
                customer_number_sealed: row
                    .customer_number_sealed
                    .as_deref()
                    .map(sealing::to_base64),
                payee,
            },
        );
    }
    Ok(out)
}

async fn store_party(
    conn: &mut PgConnection,
    binder: &Binder,
    party: &SettlementParty,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO party_bindings (account_ref, binding) VALUES ($1, $2)
         ON CONFLICT (account_ref) DO UPDATE SET binding = EXCLUDED.binding, updated_at = now()",
    )
    .bind(&party.account_ref)
    .bind(binder.bind(PARTY_BINDING, &party_binding_input(party)))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Bind these accounts' parties as they now stand: after they're written, in the same
/// transaction.
pub async fn bind_parties(
    conn: &mut PgConnection,
    binder: &Binder,
    refs: &[&str],
) -> Result<(), AppError> {
    if refs.is_empty() {
        return Ok(());
    }
    for party in parties(conn, Some(refs)).await?.values() {
        store_party(conn, binder, party).await?;
    }
    Ok(())
}

/// The bills with this biller (its details are part of each one's party).
pub async fn bills_of(conn: &mut PgConnection, biller_id: i64) -> Result<Vec<String>, AppError> {
    Ok(
        sqlx::query_scalar("SELECT account_ref FROM billing_accounts WHERE biller_id = $1")
            .bind(biller_id)
            .fetch_all(&mut *conn)
            .await?,
    )
}

/// Accounts about to change, whose bindings checked before the change: only they are
/// bound again after it ([`Checked::rebind`]). Binding afresh one that didn't check
/// would make whatever was done to it behind the Broker's back look legitimate.
pub struct Checked {
    good: Vec<String>,
}

/// Check these accounts' bindings, before changing them.
pub async fn check_parties(
    conn: &mut PgConnection,
    binder: &Binder,
    refs: &[String],
) -> Result<Checked, AppError> {
    let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
    let now = parties(conn, Some(&refs)).await?;
    let stored = party_bindings(conn, &refs).await?;
    let mut good = Vec::new();
    for r in refs {
        let ok = now.get(r).zip(stored.get(r)).is_some_and(|(p, b)| {
            binder.check(PARTY_BINDING, &party_binding_input(p), b) != Bound::No
        });
        if ok {
            good.push(r.to_string());
        } else {
            tracing::error!(
                account_ref = r,
                "its binding didn't check before a change: left as it is, for an admin"
            );
        }
    }
    Ok(Checked { good })
}

impl Checked {
    /// Bind again, as they now stand, the accounts that checked before the change.
    pub async fn rebind(self, conn: &mut PgConnection, binder: &Binder) -> Result<(), AppError> {
        let refs: Vec<&str> = self.good.iter().map(String::as_str).collect();
        bind_parties(conn, binder, &refs).await
    }
}

/// After moving these instructions' rail from `from`: bind each again, if its binding
/// checked as it was (on `from`).
pub async fn rebind_rail_change(
    conn: &mut PgConnection,
    binder: &Binder,
    ids: &[i64],
    from: common::instructions::Rail,
) -> Result<(), AppError> {
    if ids.is_empty() {
        return Ok(());
    }
    let stored = instruction_bindings(conn, ids).await?;
    let rows: Vec<instructions::Row> =
        sqlx::query_as("SELECT * FROM payment_instructions WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(&mut *conn)
            .await?;
    let mut good = Vec::new();
    for row in rows {
        let mut before = row.into_instruction()?;
        before.rail = from;
        let ok = stored.get(&before.id).is_some_and(|b| {
            binder.check(INSTRUCTION_BINDING, &instruction_binding_input(&before), b) != Bound::No
        });
        if ok {
            good.push(before.id);
        } else {
            tracing::error!(
                instruction_id = before.id,
                "its binding didn't check before its rail changed: left as it is, for an admin"
            );
        }
    }
    bind_instructions(conn, binder, &good).await
}

/// After a change the Broker makes to an instruction (its rate fixed as it's sent, its
/// amount changed): bind it again as it now stands, if its binding checked as it was
/// (`before`). False, and it's left as it is (it won't go in a file), if it didn't.
pub async fn rebind_changed(
    conn: &mut PgConnection,
    binder: &Binder,
    before: &common::instructions::Instruction,
) -> Result<bool, AppError> {
    let stored = instruction_bindings(conn, &[before.id]).await?;
    let ok = stored.get(&before.id).is_some_and(|b| {
        binder.check(INSTRUCTION_BINDING, &instruction_binding_input(before), b) != Bound::No
    });
    if ok {
        bind_instructions(conn, binder, &[before.id]).await?;
    } else {
        tracing::error!(
            instruction_id = before.id,
            "its binding didn't check before it changed: left as it is, for an admin"
        );
    }
    Ok(ok)
}

/// Bind these instructions as they now stand.
pub async fn bind_instructions(
    conn: &mut PgConnection,
    binder: &Binder,
    ids: &[i64],
) -> Result<(), AppError> {
    if ids.is_empty() {
        return Ok(());
    }
    let rows: Vec<instructions::Row> =
        sqlx::query_as("SELECT * FROM payment_instructions WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(&mut *conn)
            .await?;
    for row in rows {
        let i = row.into_instruction()?;
        sqlx::query("UPDATE payment_instructions SET binding = $2 WHERE id = $1")
            .bind(i.id)
            .bind(binder.bind(INSTRUCTION_BINDING, &instruction_binding_input(&i)))
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// The stored bindings of these accounts' parties.
pub async fn party_bindings(
    conn: &mut PgConnection,
    refs: &[&str],
) -> Result<HashMap<String, Vec<u8>>, AppError> {
    let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT account_ref, binding FROM party_bindings WHERE account_ref = ANY($1)",
    )
    .bind(refs)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().collect())
}

/// The stored bindings of these instructions (absent: none).
pub async fn instruction_bindings(
    conn: &mut PgConnection,
    ids: &[i64],
) -> Result<HashMap<i64, Vec<u8>>, AppError> {
    let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT id, binding FROM payment_instructions WHERE id = ANY($1) AND binding IS NOT NULL",
    )
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Whether an instruction and its two parties are as the Broker wrote them. `Err`:
/// which one isn't (never what it holds).
pub fn check(
    binder: &Binder,
    instruction: &Instruction,
    instruction_binding: Option<&[u8]>,
    debtor: (&SettlementParty, Option<&[u8]>),
    creditor: (&SettlementParty, Option<&[u8]>),
) -> Result<(), String> {
    let ok = |domain, data: &[u8], binding: Option<&[u8]>| {
        binding.is_some_and(|b| binder.check(domain, data, b) != Bound::No)
    };
    if !ok(
        INSTRUCTION_BINDING,
        &instruction_binding_input(instruction),
        instruction_binding,
    ) {
        return Err("the instruction".into());
    }
    for (what, (party, binding)) in [("debtor", debtor), ("creditor", creditor)] {
        if !ok(PARTY_BINDING, &party_binding_input(party), binding) {
            return Err(format!("its {what}, {}", party.account_ref));
        }
    }
    Ok(())
}

/// At start, once: bind everything from before bindings, as it stands.
pub async fn backfill(db: &PgPool, binder: &Binder) -> Result<(), AppError> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(BIND_LOCK)
        .execute(&mut *tx)
        .await?;
    let done: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM binding_backfills WHERE version = $1)")
            .bind(BACKFILL_VERSION)
            .fetch_one(&mut *tx)
            .await?;
    if done {
        return Ok(());
    }
    let all = parties(&mut tx, None).await?;
    for party in all.values() {
        store_party(&mut tx, binder, party).await?;
    }
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM payment_instructions ORDER BY id")
        .fetch_all(&mut *tx)
        .await?;
    bind_instructions(&mut tx, binder, &ids).await?;
    sqlx::query(
        "INSERT INTO binding_backfills (version, parties, instructions) VALUES ($1, $2, $3)",
    )
    .bind(BACKFILL_VERSION)
    .bind(all.len() as i64)
    .bind(ids.len() as i64)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!(
        parties = all.len(),
        instructions = ids.len(),
        "bound every account and instruction from before bindings"
    );
    Ok(())
}

/// At start, during a change of key: bind again with the new key everything whose
/// binding checks with a retired one. One that checks with neither is left as it is
/// (claims leave its instructions out) and counted.
pub async fn rebind_retired(db: &PgPool, binder: &Binder) -> Result<(), AppError> {
    if binder.retired() == 0 {
        return Ok(());
    }
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(BIND_LOCK)
        .execute(&mut *tx)
        .await?;
    let (mut moved, mut bad) = (0usize, 0usize);
    let all = parties(&mut tx, None).await?;
    let refs: Vec<&str> = all.keys().map(String::as_str).collect();
    let stored = party_bindings(&mut tx, &refs).await?;
    for party in all.values() {
        let data = party_binding_input(party);
        match stored
            .get(&party.account_ref)
            .map(|b| binder.check(PARTY_BINDING, &data, b))
        {
            Some(Bound::Current) => {}
            Some(Bound::Retired) => {
                store_party(&mut tx, binder, party).await?;
                moved += 1;
            }
            _ => bad += 1,
        }
    }
    let rows: Vec<instructions::Row> =
        sqlx::query_as("SELECT * FROM payment_instructions ORDER BY id")
            .fetch_all(&mut *tx)
            .await?;
    let ids: Vec<i64> = rows.iter().map(instructions::Row::id).collect();
    let stored = instruction_bindings(&mut tx, &ids).await?;
    let mut retired = Vec::new();
    for row in rows {
        let i = row.into_instruction()?;
        let data = instruction_binding_input(&i);
        match stored
            .get(&i.id)
            .map(|b| binder.check(INSTRUCTION_BINDING, &data, b))
        {
            Some(Bound::Current) => {}
            Some(Bound::Retired) => retired.push(i.id),
            _ => bad += 1,
        }
    }
    moved += retired.len();
    bind_instructions(&mut tx, binder, &retired).await?;
    tx.commit().await?;
    tracing::info!(
        moved,
        key = binder.key_id_hex(),
        "bindings made again with the new BINDING_KEY"
    );
    if bad > 0 {
        tracing::error!(
            bad,
            "bindings that check with no key held: their instructions won't be sent"
        );
    }
    Ok(())
}
