//! Re-sealing account numbers carried over from before the account families.
//!
//! They became EXT- accounts, but each number is still sealed under its old ACC-
//! reference, which only this app (the only holder of the private key) can fix. For
//! each one it opens the old seal, seals the number again under the new reference,
//! checks the new seal opens to the same number, and then sends them all at once: the
//! Broker swaps them in one transaction, or none if anything changed meanwhile (then it
//! starts again). Fingerprints aren't touched, so duplicates are still recognized.

use common::{
    broker::BrokerError,
    settlement::{ResealItem, ResealList},
};
use sealing::OpeningKey;

use crate::client::SettlementClient;

/// How many it re-sealed (0 if there were none). An error is retried later.
pub async fn run(client: &SettlementClient, key: &OpeningKey) -> Result<usize, String> {
    let waiting = client.reseal_list().await.map_err(describe)?;
    if waiting.items.is_empty() {
        return Ok(0);
    }
    let items = waiting
        .items
        .iter()
        .map(|item| reseal_one(key, item))
        .collect::<Result<Vec<_>, String>>()?;
    let done = client
        .reseal(&ResealList { items })
        .await
        .map_err(describe)?;
    Ok(done.count)
}

/// The new seal for one account. Errors never include a number.
fn reseal_one(key: &OpeningKey, item: &ResealItem) -> Result<ResealItem, String> {
    let number = key
        .open_base64(&item.sealed_ref, &item.number_sealed)
        .map_err(|e| format!("account {}: can't open its number: {e}", item.account_ref))?;
    let sealed = key
        .sealing_key()
        .seal(&item.account_ref, &number)
        .map_err(|e| format!("account {}: can't seal its number: {e}", item.account_ref))?;
    let sealed = sealing::to_base64(&sealed);
    let check = key.open_base64(&item.account_ref, &sealed).map_err(|e| {
        format!(
            "account {}: the new seal doesn't open: {e}",
            item.account_ref
        )
    })?;
    if check != number {
        return Err(format!(
            "account {}: the new seal opens to a different number",
            item.account_ref
        ));
    }
    Ok(ResealItem {
        account_ref: item.account_ref.clone(),
        sealed_ref: item.sealed_ref.clone(),
        number_sealed: sealed,
    })
}

fn describe(e: BrokerError) -> String {
    e.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::sensitive::Sensitive;

    #[test]
    fn reseals_under_the_new_reference() {
        let keys = sealing::generate_keys();
        let key = OpeningKey::from_base64(&keys.seal_private_key).unwrap();
        let old = key
            .sealing_key()
            .seal("ACC-00001001", &Sensitive::new("123456789"))
            .unwrap();
        let item = ResealItem {
            account_ref: "EXT-00001001".into(),
            sealed_ref: "ACC-00001001".into(),
            number_sealed: sealing::to_base64(&old),
        };
        let new = reseal_one(&key, &item).unwrap();
        assert_eq!(
            new.sealed_ref, "ACC-00001001",
            "says which seal it replaces"
        );
        assert_eq!(
            key.open_base64("EXT-00001001", &new.number_sealed)
                .unwrap()
                .expose(),
            "123456789"
        );
        assert!(key.open_base64("ACC-00001001", &new.number_sealed).is_err());
        // A seal that doesn't open under the old reference is refused, not re-sealed.
        let wrong = ResealItem {
            sealed_ref: "ACC-00009999".into(),
            ..item
        };
        assert!(reseal_one(&key, &wrong).is_err());
    }
}
