//! Moving sealed numbers and fingerprints onto new keys (the Settlement app does the
//! work: only it can open a number).
//!
//! | Method | Path                    | What it does |
//! |--------|-------------------------|--------------|
//! | GET    | `/settlement/rotation`  | What still uses a retired key ([`RotationList`]) |
//! | POST   | `/settlement/rotation`  | Swap it all in, in one transaction ([`RotationDone`] → [`Rotated`]) |
//!
//! - **Seals**: every number whose seal names a key other than `SEAL_PUBLIC_KEY`'s. The
//!   Settlement app opens it (it holds the retired private keys too) and seals it again.
//!   An external account still sealed under an older reference is sealed under its own.
//! - **Fingerprints**: when the stored ones use a key other than `FINGERPRINT_KEY` (the
//!   active key, see `fingerprint_key.rs`), all of them. The Settlement app holds both
//!   fingerprint keys meanwhile. For each it finds the identity that gives the stored
//!   fingerprint with the old key, from the prefixes listed here, so nothing it writes is
//!   a guess, and makes the new one from it. They all move, with the active key, in one
//!   transaction that holds the active key's row: no fingerprint is ever compared with
//!   one made with another key.
//!
//! - **Recovery**: when the active key is lost for good (the Broker started with
//!   `FINGERPRINT_KEY_LOST` naming it), nothing can be checked against the stored
//!   fingerprints. The list says `recover`, and each item has one prefix: the identity the
//!   Broker would take of that account today ([`identity_prefix`]). Only an admin's
//!   `settlement-app recover-fingerprints` acts on it; the swap is the same, audited as
//!   `keys.recover`. A bill moved by a biller merge, or a card turned into a bill, gets the
//!   fingerprint a new one would have: a duplicate is found as it would be today.
//!
//! The POST must be exactly what's waiting, for the same keys: otherwise it's 409 and the
//! Settlement app asks again. Everything is in one transaction, so a large database would
//! want batches; this one has a few dozen accounts.

use std::collections::BTreeSet;

use axum::{Extension, Json, extract::State, extract::rejection::JsonRejection};
use common::settlement::{Rotated, RotationDone, RotationItem, RotationList, RotationTable};
use sqlx::PgConnection;

use crate::{
    AppState, audit,
    auth::{self, Actor},
    error::AppError,
};

/// What a sealed value starts with: version (1) and the key's id (8).
const SEAL_HEADER: usize = 9;
/// The shortest a sealed value can be (header, encapsulated key, tag).
const MIN_SEALED: usize = 1 + 8 + 32 + 16;

#[derive(sqlx::FromRow)]
struct Row {
    table_name: String,
    key: String,
    sealed_for: String,
    number_sealed: Vec<u8>,
    fingerprint: Option<Vec<u8>>,
    book_fingerprint: Option<Vec<u8>>,
    routing_number: Option<String>,
    sort_code: Option<String>,
    bic: Option<String>,
    biller_id: Option<i64>,
    kind: Option<String>,
    scheme: Option<String>,
}

fn table_of(name: &str) -> Result<RotationTable, AppError> {
    Ok(match name {
        "bank" => RotationTable::Bank,
        "external" => RotationTable::External,
        "billing" => RotationTable::Billing,
        "biller" => RotationTable::Biller,
        _ => return Err(AppError::Internal(format!("unknown table {name}"))),
    })
}

fn sealed_with(sealed: &[u8], key_id: &[u8]) -> bool {
    sealed.len() >= SEAL_HEADER && sealed[0] == 1 && &sealed[1..SEAL_HEADER] == key_id
}

fn hex(bytes: &[u8]) -> Result<Vec<u8>, AppError> {
    let text = std::str::from_utf8(bytes).map_err(|_| AppError::Internal("key id".into()))?;
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16))
        .collect::<Result<_, _>>()
        .map_err(|_| AppError::Internal("key id".into()))
}

/// What's waiting, with the active key named; `lock` holds the rows (and the active
/// key's row) for the swap.
async fn waiting(
    conn: &mut PgConnection,
    s: &AppState,
    lock: bool,
) -> Result<RotationList, AppError> {
    let lock_sql = if lock { " FOR UPDATE" } else { " FOR SHARE" };
    let active: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT active FROM fingerprint_key{lock_sql}"
    )))
    .fetch_one(&mut *conn)
    .await?;
    let active = active.ok_or_else(|| AppError::Internal("no fingerprint key is active".into()))?;
    let seal_key = s.keys.sealing.key_id_hex();
    let fingerprint_key = s.keys.fingerprints.key_id().to_string();
    let all = active != fingerprint_key;
    // The active key lost for good: the Broker only started because FINGERPRINT_KEY_LOST
    // named it.
    let recover = !crate::fingerprint_key::holds(&s.keys.fingerprints, &active);
    let seal_id = hex(seal_key.as_bytes())?;

    let row_lock = if lock { " FOR UPDATE" } else { "" };
    // Every account with a sealed number: only those not sealed with the current key,
    // unless fingerprints move too (then every one with a fingerprint).
    // Each its own query (row locks can't go through a UNION), every column named.
    let mut rows: Vec<Row> = Vec::new();
    for sql in [
        "SELECT 'bank' AS table_name, account_ref AS key, account_ref AS sealed_for,
                number_sealed, fingerprint, NULL::bytea AS book_fingerprint,
                NULL::text AS routing_number, NULL::text AS sort_code, NULL::text AS bic,
                NULL::bigint AS biller_id, NULL::text AS kind, NULL::text AS scheme
         FROM bank_accounts",
        "SELECT 'external' AS table_name, account_ref AS key, sealed_ref AS sealed_for,
                number_sealed, fingerprint, book_fingerprint, routing_number, sort_code, bic,
                NULL::bigint AS biller_id, kind, scheme
         FROM external_accounts",
        "SELECT 'billing' AS table_name, account_ref AS key, account_ref AS sealed_for,
                number_sealed, fingerprint, NULL::bytea AS book_fingerprint,
                NULL::text AS routing_number, NULL::text AS sort_code, NULL::text AS bic,
                biller_id, NULL::text AS kind, NULL::text AS scheme
         FROM billing_accounts",
        "SELECT 'biller' AS table_name, id::text AS key, 'biller:' || id AS sealed_for,
                number_sealed, fingerprint, NULL::bytea AS book_fingerprint, routing_number,
                NULL::text AS sort_code, NULL::text AS bic, id AS biller_id,
                NULL::text AS kind, NULL::text AS scheme
         FROM billers WHERE number_sealed IS NOT NULL",
    ] {
        let found =
            sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!("{sql} ORDER BY 2{row_lock}")))
                .fetch_all(&mut *conn)
                .await?;
        rows.extend(found);
    }

    let mut items = Vec::new();
    for r in rows {
        let reseal = !sealed_with(&r.number_sealed, &seal_id)
            || (r.table_name == "external" && r.sealed_for != r.key);
        if !reseal && !all {
            continue;
        }
        let table = table_of(&r.table_name)?;
        let prefixes = if recover {
            vec![identity_prefix(table, &r)?]
        } else if all {
            prefixes(&mut *conn, table, &r).await?
        } else {
            Vec::new()
        };
        items.push(RotationItem {
            table,
            key: r.key,
            sealed_for: r.sealed_for,
            number_sealed: sealing::to_base64(&r.number_sealed),
            reseal,
            fingerprint: all
                .then(|| r.fingerprint.as_deref().map(sealing::to_base64))
                .flatten(),
            prefixes,
            book_fingerprint: all
                .then(|| r.book_fingerprint.as_deref().map(sealing::to_base64))
                .flatten(),
        });
    }
    Ok(RotationList {
        seal_key,
        fingerprint_active: active,
        fingerprint_key,
        recover,
        items,
    })
}

/// What the identity of the account in `r` starts with (the number follows), as the
/// Broker takes it today (`common::accounts`, `common::billers`).
fn identity_prefix(table: RotationTable, r: &Row) -> Result<String, AppError> {
    let missing = |what: &str| AppError::Internal(format!("{}: no {what}", r.key));
    Ok(match table {
        RotationTable::Bank => "bank:".into(),
        RotationTable::Biller => format!(
            "biller:{}:",
            r.routing_number
                .as_deref()
                .ok_or_else(|| missing("routing number"))?
        ),
        RotationTable::Billing => match r.biller_id {
            Some(id) => format!("bill:{id}:"),
            None => "card:".into(),
        },
        RotationTable::External => match (r.kind.as_deref(), r.scheme.as_deref()) {
            (Some("us_bank"), _) => format!(
                "us_bank:{}:",
                r.routing_number
                    .as_deref()
                    .ok_or_else(|| missing("routing number"))?
            ),
            (Some("foreign_bank"), Some("bacs")) => format!(
                "uk_bank:{}:",
                r.sort_code.as_deref().ok_or_else(|| missing("sort code"))?
            ),
            (Some("foreign_bank"), Some("sepa")) => "eu_bank:".into(),
            (Some("foreign_bank"), Some("wire")) => {
                format!("wire:{}:", r.bic.as_deref().ok_or_else(|| missing("BIC"))?)
            }
            (Some("card"), _) => "card:".into(),
            (kind, scheme) => {
                return Err(AppError::Internal(format!(
                    "{}: an external account of kind {kind:?} and scheme {scheme:?}",
                    r.key
                )));
            }
        },
    })
}

/// What the identity an account's fingerprint was taken of may start with (the number
/// follows): every form it can have had, including older ones (cards before they were
/// bills; a bill's biller before a merge). The Settlement app keeps the one that gives
/// the stored fingerprint.
async fn prefixes(
    conn: &mut PgConnection,
    table: RotationTable,
    r: &Row,
) -> Result<Vec<String>, AppError> {
    Ok(match table {
        RotationTable::Bank => vec!["bank:".into()],
        RotationTable::Biller => r
            .routing_number
            .iter()
            .map(|routing| format!("biller:{routing}:"))
            .collect(),
        RotationTable::External => {
            let mut p = Vec::new();
            if let Some(routing) = &r.routing_number {
                p.push(format!("us_bank:{routing}:"));
            }
            if let Some(sort) = &r.sort_code {
                p.push(format!("uk_bank:{sort}:"));
            }
            p.push("eu_bank:".into());
            if let Some(bic) = &r.bic {
                p.push(format!("wire:{bic}:"));
            }
            p.push("card:".into());
            p
        }
        RotationTable::Billing => {
            // Its biller, and every biller merged into it (however many merges back).
            let ids: Vec<i64> = match r.biller_id {
                Some(id) => {
                    sqlx::query_scalar(
                        "WITH RECURSIVE m(id) AS (
                             SELECT $1::bigint
                             UNION SELECT b.id FROM billers b JOIN m ON b.merged_into = m.id
                         )
                         SELECT id FROM m ORDER BY id",
                    )
                    .bind(id)
                    .fetch_all(&mut *conn)
                    .await?
                }
                None => Vec::new(),
            };
            let mut p: Vec<String> = ids.iter().map(|id| format!("bill:{id}:")).collect();
            p.push("card:".into());
            p
        }
    })
}

/// `GET /settlement/rotation`.
pub async fn list(State(s): State<AppState>) -> Result<Json<RotationList>, AppError> {
    let mut tx = s.db.begin().await?;
    let list = waiting(&mut tx, &s, false).await?;
    tx.commit().await?;
    Ok(Json(list))
}

fn decode(what: &str, key: &str, text: &str) -> Result<Vec<u8>, AppError> {
    sealing::from_base64(text)
        .map_err(|_| AppError::BadRequest(format!("the {what} for {key} isn't base64")))
}

/// `POST /settlement/rotation`.
pub async fn swap(
    State(s): State<AppState>,
    Extension(caller): Extension<auth::Caller>,
    payload: Result<Json<RotationDone>, JsonRejection>,
) -> Result<Json<Rotated>, AppError> {
    let done = payload
        .map(|Json(v)| v)
        .map_err(|e| AppError::BadRequest(e.body_text()))?;
    let actor = Actor::service(caller, "settlement-app");
    let mut tx = s.db.begin().await?;
    let now = waiting(&mut tx, &s, true).await?;
    if (
        &done.seal_key,
        &done.fingerprint_active,
        &done.fingerprint_key,
        done.recover,
    ) != (
        &now.seal_key,
        &now.fingerprint_active,
        &now.fingerprint_key,
        now.recover,
    ) {
        return Err(AppError::Conflict(format!(
            "the keys changed: the Broker seals with {} and fingerprints move from {} to {}; \
             fetch the list again",
            now.seal_key, now.fingerprint_active, now.fingerprint_key
        )));
    }
    let expected: BTreeSet<(RotationTable, &str)> = now
        .items
        .iter()
        .map(|i| (i.table, i.key.as_str()))
        .collect();
    let sent: BTreeSet<(RotationTable, &str)> = done
        .items
        .iter()
        .map(|i| (i.table, i.key.as_str()))
        .collect();
    if expected != sent || sent.len() != done.items.len() {
        return Err(AppError::Conflict(format!(
            "{} sealed numbers are waiting, and these aren't them: fetch them again",
            expected.len()
        )));
    }
    // A sealed number is part of its account's party, and a biller's of its bills' (see
    // bindings.rs): check them before, bind them again after.
    let mut affected = Vec::new();
    for item in &done.items {
        match item.table {
            RotationTable::Biller => {
                let id: i64 = item
                    .key
                    .parse()
                    .map_err(|_| AppError::BadRequest(format!("{} isn't a biller id", item.key)))?;
                affected.extend(crate::bindings::bills_of(&mut tx, id).await?);
            }
            _ => affected.push(item.key.clone()),
        }
    }
    let checked = crate::bindings::check_parties(&mut tx, &s.keys.binder, &affected).await?;
    let moving = now.fingerprints_move();
    let seal_id = hex(now.seal_key.as_bytes())?;
    let (mut resealed, mut fingerprinted) = (0, 0);
    for item in &done.items {
        let listed = now
            .items
            .iter()
            .find(|i| i.table == item.table && i.key == item.key)
            .expect("the same set");
        let sealed = match (&item.number_sealed, listed.reseal) {
            (Some(text), true) => {
                let sealed = decode("new seal", &item.key, text)?;
                if sealed.len() < MIN_SEALED || !sealed_with(&sealed, &seal_id) {
                    return Err(AppError::BadRequest(format!(
                        "the new seal for {} isn't sealed with key {}",
                        item.key, now.seal_key
                    )));
                }
                Some(sealed)
            }
            (None, false) => None,
            (_, true) => {
                return Err(AppError::BadRequest(format!(
                    "{} needs a new seal",
                    item.key
                )));
            }
            (Some(_), false) => {
                return Err(AppError::BadRequest(format!(
                    "{} is sealed with the current key already",
                    item.key
                )));
            }
        };
        let fingerprint =
            |what: &str, new: &Option<String>, had: &Option<String>| match (moving, had, new) {
                (true, Some(_), Some(text)) => {
                    let fp = decode(what, &item.key, text)?;
                    if fp.len() != 32 {
                        return Err(AppError::BadRequest(format!(
                            "the new {what} for {} isn't 32 bytes",
                            item.key
                        )));
                    }
                    Ok(Some(fp))
                }
                (true, Some(_), None) => Err(AppError::BadRequest(format!(
                    "{} needs a new {what}",
                    item.key
                ))),
                (_, _, None) => Ok(None),
                (_, _, Some(_)) => Err(AppError::BadRequest(format!(
                    "{} has no {what} to replace",
                    item.key
                ))),
            };
        let fp = fingerprint("fingerprint", &item.fingerprint, &listed.fingerprint)?;
        let book = fingerprint(
            "book fingerprint",
            &item.book_fingerprint,
            &listed.book_fingerprint,
        )?;
        let sql = match item.table {
            RotationTable::Bank => {
                "UPDATE bank_accounts SET number_sealed = COALESCE($2, number_sealed),
                     fingerprint = COALESCE($3, fingerprint), updated_at = now()
                 WHERE account_ref = $1"
            }
            RotationTable::External => {
                "UPDATE external_accounts SET number_sealed = COALESCE($2, number_sealed),
                     sealed_ref = CASE WHEN $2 IS NULL THEN sealed_ref ELSE account_ref END,
                     fingerprint = COALESCE($3, fingerprint),
                     book_fingerprint = COALESCE($4, book_fingerprint), updated_at = now()
                 WHERE account_ref = $1"
            }
            RotationTable::Billing => {
                "UPDATE billing_accounts SET number_sealed = COALESCE($2, number_sealed),
                     fingerprint = COALESCE($3, fingerprint), updated_at = now()
                 WHERE account_ref = $1"
            }
            RotationTable::Biller => {
                "UPDATE billers SET number_sealed = COALESCE($2, number_sealed),
                     fingerprint = COALESCE($3, fingerprint), updated_at = now()
                 WHERE id::text = $1"
            }
        };
        let changed = sqlx::query(sql)
            .bind(&item.key)
            .bind(&sealed)
            .bind(&fp)
            .bind(&book)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(AppError::Conflict(format!(
                "{} changed meanwhile: fetch the list again",
                item.key
            )));
        }
        resealed += usize::from(sealed.is_some());
        fingerprinted += usize::from(fp.is_some()) + usize::from(book.is_some());
    }
    checked.rebind(&mut tx, &s.keys.binder).await?;
    if moving {
        sqlx::query("UPDATE fingerprint_key SET active = $1, changed_at = now()")
            .bind(&now.fingerprint_key)
            .execute(&mut *tx)
            .await?;
    }
    if resealed > 0 || moving {
        let mut detail = Vec::new();
        if resealed > 0 {
            detail.push(format!(
                "{resealed} numbers sealed with key {}",
                now.seal_key
            ));
        }
        if now.recover {
            detail.push(format!(
                "{fingerprinted} fingerprints made again with key {} from the sealed numbers \
                 (key {} was lost)",
                now.fingerprint_key, now.fingerprint_active
            ));
        } else if moving {
            detail.push(format!(
                "{fingerprinted} fingerprints moved from key {} to {}",
                now.fingerprint_active, now.fingerprint_key
            ));
        }
        audit::record(
            &mut tx,
            &actor,
            if now.recover {
                "keys.recover"
            } else {
                "keys.rotate"
            },
            "accounts",
            &detail.join("; "),
        )
        .await?;
    }
    tx.commit().await?;
    tracing::info!(
        resealed,
        fingerprinted,
        moved = moving,
        recovered = now.recover,
        "keys rotated"
    );
    Ok(Json(Rotated {
        resealed,
        fingerprinted,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_key_in_a_seal() {
        let Ok(id) = hex(b"0102030405060708") else {
            panic!("hex didn't parse")
        };
        assert_eq!(id, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        let mut sealed = vec![1u8, 1, 2, 3, 4, 5, 6, 7, 8];
        sealed.extend([0; 48]);
        assert!(sealed_with(&sealed, &id));
        sealed[0] = 2;
        assert!(!sealed_with(&sealed, &id), "another version");
        assert!(!sealed_with(&[1, 1, 2], &id), "too short");
    }

    fn row(kind: Option<&str>, scheme: Option<&str>) -> Row {
        Row {
            table_name: "external".into(),
            key: "EXT-00001001".into(),
            sealed_for: "EXT-00001001".into(),
            number_sealed: Vec::new(),
            fingerprint: None,
            book_fingerprint: None,
            routing_number: Some("021000021".into()),
            sort_code: Some("400000".into()),
            bic: Some("DEUTDEFF".into()),
            biller_id: Some(7),
            kind: kind.map(Into::into),
            scheme: scheme.map(Into::into),
        }
    }

    #[test]
    fn the_identity_is_the_one_taken_today() {
        let p = |t, k, sc| identity_prefix(t, &row(k, sc)).ok();
        let ext = RotationTable::External;
        assert_eq!(
            p(ext, Some("us_bank"), None).as_deref(),
            Some("us_bank:021000021:")
        );
        assert_eq!(
            p(ext, Some("foreign_bank"), Some("bacs")).as_deref(),
            Some("uk_bank:400000:")
        );
        assert_eq!(
            p(ext, Some("foreign_bank"), Some("sepa")).as_deref(),
            Some("eu_bank:")
        );
        assert_eq!(
            p(ext, Some("foreign_bank"), Some("wire")).as_deref(),
            Some("wire:DEUTDEFF:")
        );
        assert_eq!(p(ext, Some("card"), None).as_deref(), Some("card:"));
        assert_eq!(
            p(ext, Some("foreign_bank"), None),
            None,
            "a scheme it doesn't know"
        );
        assert_eq!(p(RotationTable::Bank, None, None).as_deref(), Some("bank:"));
        assert_eq!(
            p(RotationTable::Billing, None, None).as_deref(),
            Some("bill:7:")
        );
        assert_eq!(
            p(RotationTable::Biller, None, None).as_deref(),
            Some("biller:021000021:")
        );
        let mut card_bill = row(None, None);
        card_bill.biller_id = None;
        assert_eq!(
            identity_prefix(RotationTable::Billing, &card_bill)
                .ok()
                .as_deref(),
            Some("card:")
        );
    }
}
