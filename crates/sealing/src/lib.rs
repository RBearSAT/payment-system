//! Sealing account numbers, IBANs and card numbers.
//!
//! Numbers are encrypted with **HPKE** (RFC 9180: X25519, HKDF-SHA256,
//! ChaCha20-Poly1305) to a public key. The two halves of the key pair live in different
//! services:
//!
//! - the Broker holds the [`SealingKey`] (public): it can seal numbers but never open
//!   them;
//! - the Settlement app holds the [`OpeningKey`] (private): it opens them only to write
//!   transaction files.
//!
//! A sealed number is bound to its account reference (it's the HPKE associated data),
//! so a sealed value copied onto a different account won't open.
//!
//! Stored format: `version (1) ‖ key id (8) ‖ encapsulated key (32) ‖ ciphertext + tag`.
//! The key id (the first 8 bytes of SHA-256 of the public key) says which key pair
//! sealed it, so keys can be rotated later.
//!
//! [`Fingerprinter`] makes the keyed hash (HMAC-SHA256) the Broker uses to spot a bank
//! account or card that's already open, without being able to read it.

use std::fmt;

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use common::sensitive::Sensitive;
use hmac::{Hmac, KeyInit, Mac};
use hpke::{
    Deserializable, Kem as _, OpModeR, OpModeS, Serializable, aead::ChaCha20Poly1305,
    kdf::HkdfSha256, kem::X25519HkdfSha256,
};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

type Kem = X25519HkdfSha256;
type Aead = ChaCha20Poly1305;
type Kdf = HkdfSha256;

const VERSION: u8 = 1;
const KEY_ID_LEN: usize = 8;
const ENCAPPED_LEN: usize = 32;
const HEADER_LEN: usize = 1 + KEY_ID_LEN + ENCAPPED_LEN;
/// HPKE "info": ties sealed values to this use, so they can't be confused with anything
/// else sealed to the same key.
const INFO: &[u8] = b"payment-system/account-number/v1";
/// HPKE "info" for a transaction file sealed in the outbox (bound to its file name).
const FILE_INFO: &[u8] = b"payment-system/outbox-file/v1";

/// Why a key or a sealed value couldn't be used. Never contains key material or plain
/// text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealError {
    /// A key from configuration isn't valid base64 of the right length.
    BadKey(&'static str),
    /// The sealed value is damaged or isn't in this format.
    Malformed,
    /// It was sealed with a different key pair (the key ids differ).
    WrongKey,
    /// Opening failed: the value was changed, or it belongs to another account.
    OpenFailed,
    Internal,
}

impl fmt::Display for SealError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadKey(what) => write!(f, "{what} isn't a valid key"),
            Self::Malformed => f.write_str("sealed value is damaged or in an unknown format"),
            Self::WrongKey => f.write_str("sealed value was sealed with a different key"),
            Self::OpenFailed => f.write_str(
                "sealed value didn't open: it was changed, or belongs to another account",
            ),
            Self::Internal => f.write_str("sealing failed"),
        }
    }
}

impl std::error::Error for SealError {}

fn key_id(public_key_bytes: &[u8]) -> [u8; KEY_ID_LEN] {
    let digest = Sha256::digest(public_key_bytes);
    let mut id = [0; KEY_ID_LEN];
    id.copy_from_slice(&digest[..KEY_ID_LEN]);
    id
}

/// The public half: seals numbers. Held by the Broker.
#[derive(Clone)]
pub struct SealingKey {
    public: <Kem as hpke::Kem>::PublicKey,
    key_id: [u8; KEY_ID_LEN],
}

impl SealingKey {
    /// From the base64 in `SEAL_PUBLIC_KEY`.
    pub fn from_base64(text: &str) -> Result<Self, SealError> {
        let bad = SealError::BadKey("SEAL_PUBLIC_KEY");
        let bytes = BASE64.decode(text.trim()).map_err(|_| bad.clone())?;
        let public = <Kem as hpke::Kem>::PublicKey::from_bytes(&bytes).map_err(|_| bad)?;
        Ok(Self {
            key_id: key_id(&bytes),
            public,
        })
    }

    pub fn to_base64(&self) -> String {
        BASE64.encode(self.public.to_bytes())
    }

    /// Which key pair this is, as 16 hex digits (safe to show: derived from the public
    /// key).
    pub fn key_id_hex(&self) -> String {
        self.key_id.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Seal `value` for the account `account_ref`.
    pub fn seal(&self, account_ref: &str, value: &Sensitive) -> Result<Vec<u8>, SealError> {
        let (encapped, ciphertext) = hpke::single_shot_seal::<Aead, Kdf, Kem>(
            &OpModeS::Base,
            &self.public,
            INFO,
            value.expose().as_bytes(),
            account_ref.as_bytes(),
        )
        .map_err(|_| SealError::Internal)?;
        let mut out = Vec::with_capacity(HEADER_LEN + ciphertext.len());
        out.push(VERSION);
        out.extend_from_slice(&self.key_id);
        out.extend_from_slice(&encapped.to_bytes());
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }
}

impl SealingKey {
    /// Seal a transaction file's `contents`, bound to its `name` (the name the bank sees,
    /// so a sealed file renamed to another won't open). Same format as a sealed number.
    pub fn seal_file(&self, name: &str, contents: &[u8]) -> Result<Vec<u8>, SealError> {
        let (encapped, ciphertext) = hpke::single_shot_seal::<Aead, Kdf, Kem>(
            &OpModeS::Base,
            &self.public,
            FILE_INFO,
            contents,
            name.as_bytes(),
        )
        .map_err(|_| SealError::Internal)?;
        let mut out = Vec::with_capacity(HEADER_LEN + ciphertext.len());
        out.push(VERSION);
        out.extend_from_slice(&self.key_id);
        out.extend_from_slice(&encapped.to_bytes());
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }
}

/// The private half: opens sealed numbers. Held only by the Settlement app.
///
/// It may also hold retired keys ([`OpeningKey::with_retired`]): a value sealed with one
/// still opens, by its key id, until the Settlement app has sealed it again with this one.
pub struct OpeningKey {
    private: <Kem as hpke::Kem>::PrivateKey,
    key_id: [u8; KEY_ID_LEN],
    retired: Vec<OpeningKey>,
}

impl OpeningKey {
    /// From the base64 in `SEAL_PRIVATE_KEY`.
    pub fn from_base64(text: &str) -> Result<Self, SealError> {
        let bad = SealError::BadKey("SEAL_PRIVATE_KEY");
        let bytes = Zeroizing::new(BASE64.decode(text.trim()).map_err(|_| bad.clone())?);
        let private = <Kem as hpke::Kem>::PrivateKey::from_bytes(&bytes).map_err(|_| bad)?;
        let public = <Kem as hpke::Kem>::sk_to_pk(&private);
        Ok(Self {
            key_id: key_id(&public.to_bytes()),
            private,
            retired: Vec::new(),
        })
    }

    /// This key, also opening what the `retired` keys sealed. A retired key the same as
    /// this one, or given twice, is left out.
    pub fn with_retired(mut self, retired: Vec<OpeningKey>) -> Self {
        for mut old in retired {
            if old.key_id != self.key_id && self.retired.iter().all(|r| r.key_id != old.key_id) {
                old.retired.clear();
                self.retired.push(old);
            }
        }
        self
    }

    /// The retired keys' ids, as 16 hex digits each.
    pub fn retired_key_ids(&self) -> Vec<String> {
        self.retired
            .iter()
            .map(|k| k.sealing_key().key_id_hex())
            .collect()
    }

    /// Whether `sealed` was sealed with this (the current) key; if not, it's to be sealed
    /// again.
    pub fn is_current(&self, sealed: &[u8]) -> bool {
        sealed.len() > HEADER_LEN
            && sealed[0] == VERSION
            && sealed[1..1 + KEY_ID_LEN] == self.key_id
    }

    /// The key that sealed `sealed`: this one, or a retired one.
    fn key_for(&self, sealed: &[u8]) -> Result<&OpeningKey, SealError> {
        if sealed.len() <= HEADER_LEN || sealed[0] != VERSION {
            return Err(SealError::Malformed);
        }
        let id = &sealed[1..1 + KEY_ID_LEN];
        if id == self.key_id {
            return Ok(self);
        }
        self.retired
            .iter()
            .find(|k| k.key_id == id)
            .ok_or(SealError::WrongKey)
    }

    /// The matching public key (of the current key).
    pub fn sealing_key(&self) -> SealingKey {
        let public = <Kem as hpke::Kem>::sk_to_pk(&self.private);
        SealingKey {
            key_id: self.key_id,
            public,
        }
    }

    /// Open a value sealed for the account `account_ref`.
    pub fn open(&self, account_ref: &str, sealed: &[u8]) -> Result<Sensitive, SealError> {
        let key = self.key_for(sealed)?;
        let encapped =
            <Kem as hpke::Kem>::EncappedKey::from_bytes(&sealed[1 + KEY_ID_LEN..HEADER_LEN])
                .map_err(|_| SealError::Malformed)?;
        let plain = Zeroizing::new(
            hpke::single_shot_open::<Aead, Kdf, Kem>(
                &OpModeR::Base,
                &key.private,
                &encapped,
                INFO,
                &sealed[HEADER_LEN..],
                account_ref.as_bytes(),
            )
            .map_err(|_| SealError::OpenFailed)?,
        );
        let text = std::str::from_utf8(&plain).map_err(|_| SealError::Malformed)?;
        Ok(Sensitive::new(text))
    }

    /// Open a transaction file sealed by [`SealingKey::seal_file`] under `name`. The
    /// contents are wiped when the result is dropped.
    pub fn open_file(&self, name: &str, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, SealError> {
        let key = self.key_for(sealed)?;
        let encapped =
            <Kem as hpke::Kem>::EncappedKey::from_bytes(&sealed[1 + KEY_ID_LEN..HEADER_LEN])
                .map_err(|_| SealError::Malformed)?;
        hpke::single_shot_open::<Aead, Kdf, Kem>(
            &OpModeR::Base,
            &key.private,
            &encapped,
            FILE_INFO,
            &sealed[HEADER_LEN..],
            name.as_bytes(),
        )
        .map(Zeroizing::new)
        .map_err(|_| SealError::OpenFailed)
    }

    /// Open a sealed value given as base64 (as the Broker sends it).
    pub fn open_base64(&self, account_ref: &str, sealed: &str) -> Result<Sensitive, SealError> {
        let bytes = BASE64.decode(sealed).map_err(|_| SealError::Malformed)?;
        self.open(account_ref, &bytes)
    }
}

/// Keyed hash of an account's identity (e.g. routing number + account number), used to
/// refuse duplicates. Held by the Broker (and by the Settlement app while it makes
/// fingerprints again with a new key). Without the key it can't be reversed or guessed by
/// trying numbers.
///
/// Each key has an id ([`Fingerprinter::key_id`]), stored beside each fingerprint, and it
/// may hold retired keys ([`Fingerprinter::with_retired`]) during a rotation.
pub struct Fingerprinter {
    key: Zeroizing<Vec<u8>>,
    key_id: String,
    retired: Vec<Fingerprinter>,
}

/// What a fingerprint key's id is the keyed hash of (see [`Fingerprinter::key_id`]).
const FINGERPRINT_KEY_ID_INFO: &[u8] = b"payment-system/fingerprint-key-id/v1";

impl Fingerprinter {
    /// From the base64 in `FINGERPRINT_KEY` (at least 32 bytes).
    pub fn from_base64(text: &str) -> Result<Self, SealError> {
        let key = Zeroizing::new(
            BASE64
                .decode(text.trim())
                .map_err(|_| SealError::BadKey("FINGERPRINT_KEY"))?,
        );
        if key.len() < 32 {
            return Err(SealError::BadKey("FINGERPRINT_KEY"));
        }
        let key_id = hmac(&key, FINGERPRINT_KEY_ID_INFO)[..KEY_ID_LEN]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok(Self {
            key,
            key_id,
            retired: Vec::new(),
        })
    }

    /// This key, also recognizing fingerprints made with the `retired` keys. A retired
    /// key the same as this one, or given twice, is left out.
    pub fn with_retired(mut self, retired: Vec<Fingerprinter>) -> Self {
        for mut old in retired {
            if old.key_id != self.key_id && self.retired.iter().all(|r| r.key_id != old.key_id) {
                old.retired.clear();
                self.retired.push(old);
            }
        }
        self
    }

    /// Which key this is, as 16 hex digits. Safe to store and show: it's a keyed hash of
    /// a fixed text, which tells nothing about the key.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// The retired keys' ids.
    pub fn retired_key_ids(&self) -> Vec<String> {
        self.retired.iter().map(|k| k.key_id.clone()).collect()
    }

    /// The fingerprint, with the current key.
    pub fn fingerprint(&self, identity: &Sensitive) -> Vec<u8> {
        hmac(&self.key, identity.expose().as_bytes())
    }

    /// The fingerprint with each key held, the current one first: what an account
    /// already open may have while a rotation is under way.
    pub fn all_fingerprints(&self, identity: &Sensitive) -> Vec<Vec<u8>> {
        std::iter::once(self)
            .chain(&self.retired)
            .map(|k| k.fingerprint(identity))
            .collect()
    }

    /// The fingerprint with the key whose id is `key_id` (the current one or a retired
    /// one), if it's held.
    pub fn fingerprint_with(&self, key_id: &str, identity: &Sensitive) -> Option<Vec<u8>> {
        std::iter::once(self)
            .chain(&self.retired)
            .find(|k| k.key_id == key_id)
            .map(|k| k.fingerprint(identity))
    }
}

/// Binds what a transaction file is made from (an account's payment details, an
/// instruction's parties and amount) with a keyed MAC: `BINDING_KEY`, held only by the
/// Broker, which binds them when they're legitimately written, and the Settlement app,
/// which checks them before writing a file. The database never sees the key, so whoever
/// can only write to the database (a leaked password, an injected query, a doctored
/// backup) can't change where money goes without the check failing.
///
/// A binding is the key's id (8 bytes) and the MAC (32). During a change of key
/// (`BINDING_KEY_OLD`) one made with a retired key still checks, as [`Bound::Retired`].
pub struct Binder {
    key: Zeroizing<Vec<u8>>,
    key_id: [u8; KEY_ID_LEN],
    retired: Vec<Binder>,
}

/// What a binding key's id is the keyed hash of.
const BINDING_KEY_ID_INFO: &[u8] = b"payment-system/binding-key-id/v1";
/// A binding's length: the key id and an HMAC-SHA256.
pub const BINDING_LEN: usize = KEY_ID_LEN + 32;

/// How a binding checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// Made with the current key over exactly this.
    Current,
    /// Made with a retired key over exactly this: good, but due to be made again.
    Retired,
    /// Not a binding of this, with any key held (or none at all).
    No,
}

impl Binder {
    /// From the base64 in `BINDING_KEY` (at least 32 bytes).
    pub fn from_base64(text: &str) -> Result<Self, SealError> {
        let key = Zeroizing::new(
            BASE64
                .decode(text.trim())
                .map_err(|_| SealError::BadKey("BINDING_KEY"))?,
        );
        if key.len() < 32 {
            return Err(SealError::BadKey("BINDING_KEY"));
        }
        let mut key_id = [0u8; KEY_ID_LEN];
        key_id.copy_from_slice(&hmac(&key, BINDING_KEY_ID_INFO)[..KEY_ID_LEN]);
        Ok(Self {
            key,
            key_id,
            retired: Vec::new(),
        })
    }

    /// This key, also accepting bindings made with the `retired` keys.
    pub fn with_retired(mut self, retired: Vec<Binder>) -> Self {
        for mut old in retired {
            if old.key_id != self.key_id && self.retired.iter().all(|r| r.key_id != old.key_id) {
                old.retired.clear();
                self.retired.push(old);
            }
        }
        self
    }

    /// Which key this is, as 16 hex digits (safe to show).
    pub fn key_id_hex(&self) -> String {
        self.key_id.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// From `BINDING_KEY`, and `BINDING_KEY_OLD` (one key, or several separated by
    /// commas) during a change of key. `Err`: what's wrong, for the start-up error.
    pub fn from_env() -> Result<Self, String> {
        let current = std::env::var("BINDING_KEY")
            .map(Zeroizing::new)
            .map_err(|_| {
                "BINDING_KEY must be set (generate keys with `settlement-app keygen`)".to_string()
            })?;
        let mut retired = Vec::new();
        if let Ok(text) = std::env::var("BINDING_KEY_OLD").map(Zeroizing::new) {
            for k in text.split(',').map(str::trim).filter(|k| !k.is_empty()) {
                retired.push(
                    Self::from_base64(k)
                        .map_err(|_| "BINDING_KEY_OLD isn't a valid key".to_string())?,
                );
            }
        }
        Ok(Self::from_base64(&current)
            .map_err(|e| e.to_string())?
            .with_retired(retired))
    }

    /// Whether an item of a claim is exactly as the Broker wrote it: its instruction and
    /// both parties, each against its binding (base64). `Err`: which isn't.
    pub fn check_item(&self, item: &common::settlement::SettlementItem) -> Result<(), String> {
        use common::settlement::{
            INSTRUCTION_BINDING, PARTY_BINDING, instruction_binding_input, party_binding_input,
        };
        let ok = |domain, data: &[u8], binding: &str| {
            from_base64(binding).is_ok_and(|b| self.check(domain, data, &b) != Bound::No)
        };
        let b = &item.bindings;
        if !ok(
            INSTRUCTION_BINDING,
            &instruction_binding_input(&item.instruction),
            &b.instruction,
        ) {
            return Err(format!("instruction #{}", item.instruction.id));
        }
        for (what, party, binding) in [
            ("debtor", &item.debtor, &b.debtor),
            ("creditor", &item.creditor, &b.creditor),
        ] {
            if !ok(PARTY_BINDING, &party_binding_input(party), binding) {
                return Err(format!(
                    "instruction #{}'s {what}, {}",
                    item.instruction.id, party.account_ref
                ));
            }
        }
        Ok(())
    }

    /// How many retired keys it accepts.
    pub fn retired(&self) -> usize {
        self.retired.len()
    }

    fn mac(&self, domain: &str, data: &[u8]) -> Vec<u8> {
        let mut input = Vec::with_capacity(domain.len() + 1 + data.len());
        input.extend_from_slice(domain.as_bytes());
        input.push(0);
        input.extend_from_slice(data);
        hmac(&self.key, &input)
    }

    /// The binding of `data`, with the current key. `domain` says what it is (e.g.
    /// "payment-system/binding/party/v1"), so a binding of one thing is never taken for
    /// another's.
    pub fn bind(&self, domain: &str, data: &[u8]) -> Vec<u8> {
        let mut out = self.key_id.to_vec();
        out.extend_from_slice(&self.mac(domain, data));
        out
    }

    /// Whether `binding` is one of `data`'s, in constant time for the MAC itself.
    pub fn check(&self, domain: &str, data: &[u8], binding: &[u8]) -> Bound {
        if binding.len() != BINDING_LEN {
            return Bound::No;
        }
        let (id, mac) = binding.split_at(KEY_ID_LEN);
        let Some((k, current)) = std::iter::once((self, true))
            .chain(self.retired.iter().map(|r| (r, false)))
            .find(|(k, _)| k.key_id == id)
        else {
            return Bound::No;
        };
        let mut m =
            <Hmac<Sha256> as KeyInit>::new_from_slice(&k.key).expect("HMAC takes any key size");
        m.update(domain.as_bytes());
        m.update(&[0]);
        m.update(data);
        match (m.verify_slice(mac).is_ok(), current) {
            (true, true) => Bound::Current,
            (true, false) => Bound::Retired,
            (false, _) => Bound::No,
        }
    }
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    // Can't fail: HMAC accepts a key of any length.
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC takes any key size");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// Base64 for sending a sealed value as JSON.
pub fn to_base64(bytes: &[u8]) -> String {
    BASE64.encode(bytes)
}

/// The bytes of a sealed value sent as base64 (see [`to_base64`]).
pub fn from_base64(text: &str) -> Result<Vec<u8>, SealError> {
    BASE64.decode(text).map_err(|_| SealError::Malformed)
}

/// Fresh keys for every setting, as `NAME=value` lines (printed by
/// `settlement-app keygen`).
pub struct GeneratedKeys {
    pub seal_public_key: String,
    pub seal_private_key: Zeroizing<String>,
    pub fingerprint_key: Zeroizing<String>,
    pub settlement_token: Zeroizing<String>,
    /// The instruction apps' token for the Broker (Funds Transfer, Disbursements, Bill Payment).
    pub instruction_token: Zeroizing<String>,
    /// Account Management's token for the Broker.
    pub account_token: Zeroizing<String>,
    /// External accounts' token for the Broker.
    pub external_account_token: Zeroizing<String>,
    /// Money's token for the Broker.
    pub money_token: Zeroizing<String>,
    /// The Broker's own Postgres password (48 hex characters: safe inside a URL).
    pub broker_db_password: Zeroizing<String>,
    /// For the correspondent bank: the Broker and the Settlement app present it.
    pub correspondent_token: Zeroizing<String>,
    /// The Broker's and the Settlement app's (see [`Binder`]).
    pub binding_key: Zeroizing<String>,
}

pub fn generate_keys() -> GeneratedKeys {
    let (private, public) = Kem::gen_keypair();
    let bytes = |n: usize| {
        let mut bytes = Zeroizing::new(vec![0u8; n]);
        // `keygen` only. Without the OS random number generator there are no safe keys to
        // print, so stopping is the right answer.
        getrandom::fill(&mut bytes).expect("the OS random number generator failed");
        bytes
    };
    let random = |n: usize| Zeroizing::new(BASE64.encode(&*bytes(n)));
    let hex = |n: usize| {
        Zeroizing::new(
            bytes(n)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        )
    };
    GeneratedKeys {
        seal_public_key: BASE64.encode(public.to_bytes()),
        seal_private_key: Zeroizing::new(BASE64.encode(private.to_bytes())),
        fingerprint_key: random(32),
        settlement_token: random(32),
        instruction_token: random(32),
        account_token: random(32),
        external_account_token: random(32),
        money_token: random(32),
        broker_db_password: hex(24),
        correspondent_token: random(32),
        binding_key: random(32),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn bindings() {
        let k = generate_keys();
        let b = Binder::from_base64(&k.binding_key).unwrap();
        let mac = b.bind("d/v1", b"ACC-1 to EXT-2, 100 USD");
        assert_eq!(mac.len(), BINDING_LEN);
        assert_eq!(
            b.check("d/v1", b"ACC-1 to EXT-2, 100 USD", &mac),
            Bound::Current
        );
        // Anything else: other data, another domain, damaged, empty, another key.
        assert_eq!(b.check("d/v1", b"ACC-1 to EXT-9, 100 USD", &mac), Bound::No);
        assert_eq!(b.check("e/v1", b"ACC-1 to EXT-2, 100 USD", &mac), Bound::No);
        let mut bad = mac.clone();
        bad[20] ^= 1;
        assert_eq!(b.check("d/v1", b"ACC-1 to EXT-2, 100 USD", &bad), Bound::No);
        assert_eq!(b.check("d/v1", b"ACC-1 to EXT-2, 100 USD", &[]), Bound::No);
        let other = Binder::from_base64(&generate_keys().binding_key).unwrap();
        assert_eq!(
            other.check("d/v1", b"ACC-1 to EXT-2, 100 USD", &mac),
            Bound::No
        );
        // During a change of key the old binding still checks, as retired.
        let new = Binder::from_base64(&generate_keys().binding_key)
            .unwrap()
            .with_retired(vec![Binder::from_base64(&k.binding_key).unwrap()]);
        assert_eq!(new.retired(), 1);
        assert_eq!(
            new.check("d/v1", b"ACC-1 to EXT-2, 100 USD", &mac),
            Bound::Retired
        );
        assert_ne!(new.key_id_hex(), b.key_id_hex());
        assert!(Binder::from_base64("c2hvcnQ=").is_err());
    }

    #[test]
    fn files_seal_to_their_name() {
        let keys = generate_keys();
        let open = OpeningKey::from_base64(&keys.seal_private_key).unwrap();
        let seal = open.sealing_key();
        let sealed = seal
            .seal_file(
                "ach-000001-x.ach",
                b"101 line
",
            )
            .unwrap();
        assert!(
            !sealed.windows(8).any(|w| w == b"101 line"),
            "no plain text"
        );
        assert_eq!(
            &open.open_file("ach-000001-x.ach", &sealed).unwrap()[..],
            b"101 line
"
        );
        assert_eq!(
            open.open_file("ach-000002-x.ach", &sealed).unwrap_err(),
            SealError::OpenFailed
        );
        // A sealed account number isn't a file, nor the other way round.
        let number = seal
            .seal(
                "ach-000001-x.ach",
                &Sensitive::new(
                    "101 line
",
                ),
            )
            .unwrap();
        assert_eq!(
            open.open_file("ach-000001-x.ach", &number).unwrap_err(),
            SealError::OpenFailed
        );
        assert_eq!(
            open.open("ach-000001-x.ach", &sealed).unwrap_err(),
            SealError::OpenFailed
        );
    }

    use super::*;

    #[test]
    fn each_app_has_its_own_token() {
        let k = generate_keys();
        let tokens = [
            k.instruction_token.as_str(),
            k.account_token.as_str(),
            k.external_account_token.as_str(),
            k.money_token.as_str(),
            k.settlement_token.as_str(),
        ];
        assert!(tokens.iter().all(|t| t.len() >= 32));
        let distinct: std::collections::HashSet<_> = tokens.into_iter().collect();
        assert_eq!(distinct.len(), 5);
    }

    fn keys() -> (OpeningKey, SealingKey) {
        let g = generate_keys();
        let opening = OpeningKey::from_base64(&g.seal_private_key).unwrap();
        let sealing = SealingKey::from_base64(&g.seal_public_key).unwrap();
        (opening, sealing)
    }

    #[test]
    fn round_trip() {
        let (opening, sealing) = keys();
        let number = Sensitive::new("4242424242424242");
        let sealed = sealing.seal("ACC-00001001", &number).unwrap();
        assert_eq!(opening.open("ACC-00001001", &sealed).unwrap(), number);
        assert_eq!(
            opening
                .open_base64("ACC-00001001", &to_base64(&sealed))
                .unwrap(),
            number
        );
        // The derived public key matches the configured one.
        assert_eq!(opening.sealing_key().to_base64(), sealing.to_base64());
    }

    #[test]
    fn sealed_values_hide_the_number_and_differ_each_time() {
        let (_, sealing) = keys();
        let number = Sensitive::new("123456789");
        let a = sealing.seal("ACC-1", &number).unwrap();
        let b = sealing.seal("ACC-1", &number).unwrap();
        assert_ne!(a, b, "random per seal");
        assert!(!a.windows(9).any(|w| w == b"123456789"));
    }

    #[test]
    fn only_opens_for_its_own_account() {
        let (opening, sealing) = keys();
        let sealed = sealing.seal("ACC-1", &Sensitive::new("123456789")).unwrap();
        assert_eq!(opening.open("ACC-2", &sealed), Err(SealError::OpenFailed));
    }

    #[test]
    fn refuses_other_keys_and_tampering() {
        let (_, sealing) = keys();
        let (other_opening, _) = keys();
        let sealed = sealing.seal("ACC-1", &Sensitive::new("123456789")).unwrap();
        assert_eq!(
            other_opening.open("ACC-1", &sealed),
            Err(SealError::WrongKey)
        );

        let (opening, sealing) = keys();
        let mut sealed = sealing.seal("ACC-1", &Sensitive::new("123456789")).unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 1;
        assert_eq!(opening.open("ACC-1", &sealed), Err(SealError::OpenFailed));
        assert_eq!(opening.open("ACC-1", &[VERSION]), Err(SealError::Malformed));
    }

    #[test]
    fn bad_keys_are_refused() {
        assert!(SealingKey::from_base64("not base64!").is_err());
        assert!(SealingKey::from_base64(&BASE64.encode([1u8; 5])).is_err());
        assert!(OpeningKey::from_base64("").is_err());
        assert!(Fingerprinter::from_base64(&BASE64.encode([1u8; 16])).is_err());
    }

    #[test]
    fn fingerprints_are_stable_and_keyed() {
        let g1 = generate_keys();
        let g2 = generate_keys();
        let f1 = Fingerprinter::from_base64(&g1.fingerprint_key).unwrap();
        let f2 = Fingerprinter::from_base64(&g2.fingerprint_key).unwrap();
        let id = Sensitive::new("us_bank:021000021:123456789");
        assert_eq!(f1.fingerprint(&id), f1.fingerprint(&id));
        assert_ne!(f1.fingerprint(&id), f2.fingerprint(&id));
        assert_ne!(
            f1.fingerprint(&id),
            f1.fingerprint(&Sensitive::new("us_bank:021000021:123456780"))
        );
    }

    #[test]
    fn retired_keys_still_open_what_they_sealed() {
        let (old, old_public) = keys();
        let (new, new_public) = keys();
        let number = Sensitive::new("123456789");
        let by_old = old_public.seal("ACC-1", &number).unwrap();
        let by_new = new_public.seal("ACC-1", &number).unwrap();
        let file_by_old = old_public.seal_file("ach-1.ach", b"file").unwrap();

        assert_eq!(new.open("ACC-1", &by_old), Err(SealError::WrongKey));
        let old_id = old.sealing_key().key_id_hex();
        let both = new.with_retired(vec![old]);
        assert_eq!(both.retired_key_ids(), vec![old_id]);
        assert_eq!(both.open("ACC-1", &by_old).unwrap(), number);
        assert_eq!(both.open("ACC-1", &by_new).unwrap(), number);
        assert_eq!(
            &*both.open_file("ach-1.ach", &file_by_old).unwrap(),
            b"file"
        );
        assert!(
            both.open("ACC-2", &by_old).is_err(),
            "still bound to its account"
        );
        assert!(both.is_current(&by_new));
        assert!(!both.is_current(&by_old));
        assert!(!both.is_current(b"x"));
        assert_eq!(
            both.sealing_key().key_id_hex(),
            new_public.key_id_hex(),
            "seals with the current key"
        );
    }

    #[test]
    fn a_retired_key_like_the_current_one_is_left_out() {
        let g = generate_keys();
        let key = || OpeningKey::from_base64(&g.seal_private_key).unwrap();
        assert!(key().with_retired(vec![key()]).retired_key_ids().is_empty());
        let f = || Fingerprinter::from_base64(&g.fingerprint_key).unwrap();
        assert!(f().with_retired(vec![f()]).retired_key_ids().is_empty());
    }

    #[test]
    fn fingerprint_keys_have_ids_and_retired_ones_are_kept() {
        let (g1, g2) = (generate_keys(), generate_keys());
        let old = Fingerprinter::from_base64(&g1.fingerprint_key).unwrap();
        let new = Fingerprinter::from_base64(&g2.fingerprint_key).unwrap();
        let (old_id, new_id) = (old.key_id().to_string(), new.key_id().to_string());
        assert_eq!(old_id.len(), 16);
        assert_ne!(old_id, new_id);
        assert_eq!(
            Fingerprinter::from_base64(&g1.fingerprint_key)
                .unwrap()
                .key_id(),
            old_id,
            "the same key, the same id"
        );
        let identity = Sensitive::new("bank:123456789");
        let (by_old, by_new) = (old.fingerprint(&identity), new.fingerprint(&identity));
        let both = new.with_retired(vec![old]);
        assert_eq!(
            both.fingerprint(&identity),
            by_new,
            "made with the current key"
        );
        assert_eq!(
            both.all_fingerprints(&identity),
            vec![by_new.clone(), by_old.clone()]
        );
        assert_eq!(both.fingerprint_with(&old_id, &identity), Some(by_old));
        assert_eq!(both.fingerprint_with(&new_id, &identity), Some(by_new));
        assert_eq!(both.fingerprint_with("0000000000000000", &identity), None);
    }
}
