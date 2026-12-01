//! Key rotation: moving every sealed number and fingerprint onto the current keys.
//!
//! At start-up, and until there's nothing left, this app asks the Broker what still uses
//! a retired key (`GET /settlement/rotation`), does it, and sends it all back at once
//! (`POST`; the Broker swaps it in one transaction, see the Broker's `rotation.rs`):
//!
//! - a number sealed with a retired key (`SEAL_PRIVATE_KEY_OLD`) is opened and sealed
//!   again with `SEAL_PRIVATE_KEY`'s, and checked to open to the same number;
//! - when the Broker's fingerprints move to a new key, this app needs both keys
//!   (`FINGERPRINT_KEY`, the Broker's new one, and `FINGERPRINT_KEY_OLD`). For each
//!   number it finds the listed prefix whose identity gives the stored fingerprint with
//!   the old key, and makes the new fingerprint of that same identity. One it can't match
//!   stops the rotation (nothing is written): it would be a guess.
//!
//! Outbox files sealed with a retired key are sealed again when the outbox is tidied
//! (`outbox.rs`). Once nothing is left, the `*_OLD` settings can go.
//!
//! **Recovery** ([`recover`], `settlement-app recover-fingerprints`): when the key the
//! stored fingerprints use is lost for good, there's nothing to check them against. The
//! Broker (started with `FINGERPRINT_KEY_LOST`) lists one identity prefix per account, and
//! each fingerprint is made afresh from it and the opened number with `FINGERPRINT_KEY`.
//! It's never done in the background: an admin runs it, once the key is known to be gone.

use common::{
    sensitive::Sensitive,
    settlement::{RotatedItem, RotationDone, RotationItem, RotationList},
};
use sealing::{Fingerprinter, OpeningKey};

use crate::client::SettlementClient;

/// What a round did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Round {
    pub resealed: usize,
    pub fingerprinted: usize,
    /// Fingerprints moved to a new key in this round.
    pub moved: bool,
}

/// One round: nothing to do is `Ok(Round::default())`. An error is retried later.
pub async fn run(
    client: &SettlementClient,
    key: &OpeningKey,
    fingerprints: Option<&Fingerprinter>,
) -> Result<Round, String> {
    let list = client.rotation_list().await.map_err(|e| e.to_string())?;
    if list.items.is_empty() && !list.fingerprints_move() {
        return Ok(Round::default());
    }
    let done = work(&list, key, fingerprints)?;
    let rotated = client.rotate(&done).await.map_err(|e| e.to_string())?;
    Ok(Round {
        resealed: rotated.resealed,
        fingerprinted: rotated.fingerprinted,
        moved: list.fingerprints_move(),
    })
}

/// Everything the list asks for, checked. Errors name the account, never a number.
fn work(
    list: &RotationList,
    key: &OpeningKey,
    fingerprints: Option<&Fingerprinter>,
) -> Result<RotationDone, String> {
    if list.recover {
        return Err(format!(
            "the stored fingerprints' key {} is lost: an admin makes them again with \
             `settlement-app recover-fingerprints` (README: Recovering a lost fingerprint key)",
            list.fingerprint_active
        ));
    }
    check_seal_key(list, key)?;
    let fingerprints = if list.fingerprints_move() {
        let f = fingerprints.ok_or_else(|| {
            format!(
                "the Broker's fingerprints move from key {} to {}: give this app \
                 FINGERPRINT_KEY (the Broker's) and FINGERPRINT_KEY_OLD",
                list.fingerprint_active, list.fingerprint_key
            )
        })?;
        if f.key_id() != list.fingerprint_key {
            return Err(format!(
                "the Broker's FINGERPRINT_KEY is key {} but this app's is {}",
                list.fingerprint_key,
                f.key_id()
            ));
        }
        if f.fingerprint_with(&list.fingerprint_active, &Sensitive::new(""))
            .is_none()
        {
            return Err(format!(
                "the stored fingerprints use key {}: give this app that key as FINGERPRINT_KEY_OLD",
                list.fingerprint_active
            ));
        }
        Some(f)
    } else {
        None
    };
    let items = list
        .items
        .iter()
        .map(|item| one(list, item, key, fingerprints))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RotationDone {
        seal_key: list.seal_key.clone(),
        fingerprint_active: list.fingerprint_active.clone(),
        fingerprint_key: list.fingerprint_key.clone(),
        recover: false,
        items,
    })
}

fn check_seal_key(list: &RotationList, key: &OpeningKey) -> Result<(), String> {
    let ours = key.sealing_key().key_id_hex();
    if list.items.iter().any(|i| i.reseal) && ours != list.seal_key {
        return Err(format!(
            "the Broker seals with key {} but SEAL_PRIVATE_KEY is key {ours}: they must be a pair",
            list.seal_key
        ));
    }
    Ok(())
}

/// What `recover-fingerprints` did.
#[derive(Debug, PartialEq, Eq)]
pub struct Recovered {
    pub lost: String,
    pub key: String,
    pub resealed: usize,
    pub fingerprinted: usize,
}

/// `settlement-app recover-fingerprints`: every fingerprint made again with
/// `fingerprints` (the Broker's `FINGERPRINT_KEY`), from the sealed numbers.
pub async fn recover_all(
    client: &SettlementClient,
    key: &OpeningKey,
    fingerprints: &Fingerprinter,
) -> Result<Recovered, String> {
    let list = client.rotation_list().await.map_err(|e| e.to_string())?;
    let done = recover(&list, key, fingerprints)?;
    let rotated = client.rotate(&done).await.map_err(|e| e.to_string())?;
    Ok(Recovered {
        lost: list.fingerprint_active,
        key: list.fingerprint_key,
        resealed: rotated.resealed,
        fingerprinted: rotated.fingerprinted,
    })
}

/// The list made good without the lost key: numbers opened (and sealed again where
/// asked), each fingerprint taken of the one identity listed.
fn recover(
    list: &RotationList,
    key: &OpeningKey,
    f: &Fingerprinter,
) -> Result<RotationDone, String> {
    if !list.recover {
        return Err(format!(
            "nothing to recover: the Broker holds the fingerprint key its data uses ({}). \
             Recovery is for a key lost for good, with the Broker started with \
             FINGERPRINT_KEY_LOST naming it",
            list.fingerprint_active
        ));
    }
    if f.key_id() != list.fingerprint_key {
        return Err(format!(
            "the Broker's FINGERPRINT_KEY is key {} but this one is {}: give this command the \
             Broker's",
            list.fingerprint_key,
            f.key_id()
        ));
    }
    check_seal_key(list, key)?;
    let items = list
        .items
        .iter()
        .map(|item| {
            let who = &item.key;
            let [prefix] = item.prefixes.as_slice() else {
                return Err(format!(
                    "{who}: the Broker listed no single identity for it"
                ));
            };
            let mut done = one(list, item, key, None)?;
            let number = key
                .open_base64(&item.sealed_for, &item.number_sealed)
                .map_err(|e| format!("{who}: can't open its number: {e}"))?;
            let make = |p: &str| {
                sealing::to_base64(
                    &f.fingerprint(&Sensitive::new(format!("{p}{}", number.expose()))),
                )
            };
            done.fingerprint = item.fingerprint.as_ref().map(|_| make(prefix));
            done.book_fingerprint = item.book_fingerprint.as_ref().map(|_| make("bank:"));
            Ok(done)
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(RotationDone {
        seal_key: list.seal_key.clone(),
        fingerprint_active: list.fingerprint_active.clone(),
        fingerprint_key: list.fingerprint_key.clone(),
        recover: true,
        items,
    })
}

fn one(
    list: &RotationList,
    item: &RotationItem,
    key: &OpeningKey,
    fingerprints: Option<&Fingerprinter>,
) -> Result<RotatedItem, String> {
    let who = &item.key;
    let number = key
        .open_base64(&item.sealed_for, &item.number_sealed)
        .map_err(|e| format!("{who}: can't open its number: {e}"))?;
    let number_sealed = if item.reseal {
        // Bound to the account itself (an external one sealed under an older reference
        // moves to its own), or to the biller.
        let bound_to = if item.sealed_for.starts_with("biller:") {
            item.sealed_for.as_str()
        } else {
            item.key.as_str()
        };
        let sealed = key
            .sealing_key()
            .seal(bound_to, &number)
            .map_err(|e| format!("{who}: can't seal its number: {e}"))?;
        let check = key
            .open(bound_to, &sealed)
            .map_err(|e| format!("{who}: the new seal doesn't open: {e}"))?;
        if check != number {
            return Err(format!("{who}: the new seal opens to a different number"));
        }
        Some(sealing::to_base64(&sealed))
    } else {
        None
    };
    let (fingerprint, book_fingerprint) = match fingerprints {
        Some(f) => (
            item.fingerprint
                .as_deref()
                .map(|stored| refingerprint(list, f, who, stored, &item.prefixes, &number))
                .transpose()?,
            item.book_fingerprint
                .as_deref()
                .map(|stored| refingerprint(list, f, who, stored, &["bank:".to_string()], &number))
                .transpose()?,
        ),
        None => (None, None),
    };
    Ok(RotatedItem {
        table: item.table,
        key: item.key.clone(),
        number_sealed,
        fingerprint,
        book_fingerprint,
    })
}

/// The new fingerprint of the identity (one of `prefixes` + `number`) whose fingerprint
/// with the active key is `stored`.
fn refingerprint(
    list: &RotationList,
    f: &Fingerprinter,
    who: &str,
    stored: &str,
    prefixes: &[String],
    number: &Sensitive,
) -> Result<String, String> {
    let stored =
        sealing::from_base64(stored).map_err(|_| format!("{who}: its fingerprint isn't base64"))?;
    for prefix in prefixes {
        let identity = Sensitive::new(format!("{prefix}{}", number.expose()));
        if f.fingerprint_with(&list.fingerprint_active, &identity)
            .as_deref()
            == Some(&stored[..])
        {
            let new = f
                .fingerprint_with(&list.fingerprint_key, &identity)
                .ok_or_else(|| format!("{who}: no key {}", list.fingerprint_key))?;
            return Ok(sealing::to_base64(&new));
        }
    }
    Err(format!(
        "{who}: none of its possible identities gives its fingerprint with key {}, so it \
         can't be made again: nothing was rotated",
        list.fingerprint_active
    ))
}

#[cfg(test)]
mod tests {
    use common::settlement::RotationTable;

    use super::*;

    struct Keys {
        old: (String, String),
        new: (String, String),
    }

    fn keys() -> Keys {
        let (a, b) = (sealing::generate_keys(), sealing::generate_keys());
        Keys {
            old: (
                a.seal_private_key.to_string(),
                a.fingerprint_key.to_string(),
            ),
            new: (
                b.seal_private_key.to_string(),
                b.fingerprint_key.to_string(),
            ),
        }
    }

    fn opening(k: &str) -> OpeningKey {
        OpeningKey::from_base64(k).unwrap()
    }

    fn fp(k: &str) -> Fingerprinter {
        Fingerprinter::from_base64(k).unwrap()
    }

    /// An external payee at this Bank (so with a book fingerprint), sealed and
    /// fingerprinted with the old keys.
    fn payee(k: &Keys) -> RotationItem {
        let number = Sensitive::new("123456789");
        let old = opening(&k.old.0);
        let f = fp(&k.old.1);
        RotationItem {
            table: RotationTable::External,
            key: "EXT-00001001".into(),
            sealed_for: "EXT-00001001".into(),
            number_sealed: sealing::to_base64(
                &old.sealing_key().seal("EXT-00001001", &number).unwrap(),
            ),
            reseal: true,
            fingerprint: Some(sealing::to_base64(
                &f.fingerprint(&Sensitive::new("us_bank:021000021:123456789")),
            )),
            prefixes: vec![
                "eu_bank:".into(),
                "us_bank:021000021:".into(),
                "card:".into(),
            ],
            book_fingerprint: Some(sealing::to_base64(
                &f.fingerprint(&Sensitive::new("bank:123456789")),
            )),
        }
    }

    fn list(k: &Keys, items: Vec<RotationItem>) -> RotationList {
        RotationList {
            seal_key: opening(&k.new.0).sealing_key().key_id_hex(),
            fingerprint_active: fp(&k.old.1).key_id().into(),
            fingerprint_key: fp(&k.new.1).key_id().into(),
            recover: false,
            items,
        }
    }

    /// The list a Broker whose fingerprint key is lost gives: one identity each.
    fn lost(k: &Keys) -> RotationList {
        let mut l = list(k, vec![payee(k)]);
        l.recover = true;
        l.items[0].reseal = false;
        l.items[0].prefixes = vec!["us_bank:021000021:".into()];
        l
    }

    #[test]
    fn recovers_each_fingerprint_from_its_one_identity() {
        let k = keys();
        let key = opening(&k.old.0);
        let mut l = lost(&k);
        l.seal_key = key.sealing_key().key_id_hex();
        let new = fp(&k.new.1);
        let done = recover(&l, &key, &new).unwrap();
        assert!(done.recover);
        let item = &done.items[0];
        assert!(item.number_sealed.is_none(), "its seal stays");
        assert_eq!(
            item.fingerprint.as_deref().unwrap(),
            sealing::to_base64(&new.fingerprint(&Sensitive::new("us_bank:021000021:123456789")))
        );
        assert_eq!(
            item.book_fingerprint.as_deref().unwrap(),
            sealing::to_base64(&new.fingerprint(&Sensitive::new("bank:123456789")))
        );
    }

    #[test]
    fn recovery_is_only_by_hand_and_only_for_a_lost_key() {
        let k = keys();
        let key = opening(&k.old.0);
        let mut l = lost(&k);
        l.seal_key = key.sealing_key().key_id_hex();
        let f = fp(&k.new.1).with_retired(vec![fp(&k.old.1)]);
        assert!(
            work(&l, &key, Some(&f))
                .unwrap_err()
                .contains("recover-fingerprints"),
            "the background round leaves it to an admin"
        );
        assert!(
            recover(&l, &key, &fp(&k.old.1))
                .unwrap_err()
                .contains("give this command the Broker's")
        );
        let mut one_too_many = l.clone();
        one_too_many.items[0].prefixes.push("card:".into());
        assert!(
            recover(&one_too_many, &key, &fp(&k.new.1))
                .unwrap_err()
                .contains("no single identity")
        );
        l.recover = false;
        assert!(
            recover(&l, &key, &fp(&k.new.1))
                .unwrap_err()
                .contains("nothing to recover")
        );
    }

    #[test]
    fn reseals_and_makes_the_fingerprints_again() {
        let k = keys();
        let key = opening(&k.new.0).with_retired(vec![opening(&k.old.0)]);
        let f = fp(&k.new.1).with_retired(vec![fp(&k.old.1)]);
        let done = work(&list(&k, vec![payee(&k)]), &key, Some(&f)).unwrap();
        let item = &done.items[0];
        let sealed = sealing::from_base64(item.number_sealed.as_deref().unwrap()).unwrap();
        assert!(key.is_current(&sealed));
        assert_eq!(
            key.open("EXT-00001001", &sealed).unwrap().expose(),
            "123456789"
        );
        let new = fp(&k.new.1);
        assert_eq!(
            item.fingerprint.as_deref().unwrap(),
            sealing::to_base64(&new.fingerprint(&Sensitive::new("us_bank:021000021:123456789"))),
            "the identity whose old fingerprint matched, with the new key"
        );
        assert_eq!(
            item.book_fingerprint.as_deref().unwrap(),
            sealing::to_base64(&new.fingerprint(&Sensitive::new("bank:123456789")))
        );
    }

    #[test]
    fn needs_both_fingerprint_keys_when_they_move() {
        let k = keys();
        let key = opening(&k.new.0).with_retired(vec![opening(&k.old.0)]);
        let l = list(&k, vec![payee(&k)]);
        assert!(
            work(&l, &key, None)
                .unwrap_err()
                .contains("FINGERPRINT_KEY_OLD")
        );
        let only_new = fp(&k.new.1);
        assert!(
            work(&l, &key, Some(&only_new))
                .unwrap_err()
                .contains("FINGERPRINT_KEY_OLD")
        );
        let wrong = fp(&k.old.1);
        assert!(
            work(&l, &key, Some(&wrong))
                .unwrap_err()
                .contains("this app's is")
        );
    }

    #[test]
    fn a_fingerprint_no_prefix_explains_stops_everything() {
        let k = keys();
        let key = opening(&k.new.0).with_retired(vec![opening(&k.old.0)]);
        let f = fp(&k.new.1).with_retired(vec![fp(&k.old.1)]);
        let mut odd = payee(&k);
        odd.prefixes = vec!["eu_bank:".into()];
        let err = work(&list(&k, vec![payee(&k), odd]), &key, Some(&f)).unwrap_err();
        assert!(
            err.contains("EXT-00001001") && err.contains("nothing was rotated"),
            "{err}"
        );
        assert!(!err.contains("123456789"), "never the number");
    }

    #[test]
    fn seals_only_when_fingerprints_stay() {
        let k = keys();
        let key = opening(&k.new.0).with_retired(vec![opening(&k.old.0)]);
        let mut l = list(&k, vec![payee(&k)]);
        l.fingerprint_active = l.fingerprint_key.clone();
        l.items[0].fingerprint = None;
        l.items[0].book_fingerprint = None;
        let done = work(&l, &key, None).unwrap();
        assert!(done.items[0].number_sealed.is_some());
        assert!(done.items[0].fingerprint.is_none());
    }

    #[test]
    fn a_seal_key_that_isnt_the_brokers_pair_is_refused() {
        let k = keys();
        let key = opening(&k.old.0);
        let mut l = list(&k, vec![payee(&k)]);
        l.fingerprint_active = l.fingerprint_key.clone();
        assert!(work(&l, &key, None).unwrap_err().contains("must be a pair"));
    }

    #[test]
    fn a_biller_stays_bound_to_the_biller() {
        let k = keys();
        let key = opening(&k.new.0).with_retired(vec![opening(&k.old.0)]);
        let number = Sensitive::new("555000111");
        let item = RotationItem {
            table: RotationTable::Biller,
            key: "3".into(),
            sealed_for: "biller:3".into(),
            number_sealed: sealing::to_base64(
                &opening(&k.old.0)
                    .sealing_key()
                    .seal("biller:3", &number)
                    .unwrap(),
            ),
            reseal: true,
            fingerprint: None,
            prefixes: vec![],
            book_fingerprint: None,
        };
        let mut l = list(&k, vec![item]);
        l.fingerprint_active = l.fingerprint_key.clone();
        let done = work(&l, &key, None).unwrap();
        let sealed = sealing::from_base64(done.items[0].number_sealed.as_deref().unwrap()).unwrap();
        assert_eq!(key.open("biller:3", &sealed).unwrap(), number);
    }
}
