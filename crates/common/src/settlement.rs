//! What the Broker and the Settlement app exchange to send instructions to the banks.
//!
//! The Settlement app claims a batch of pending instructions on one rail; the Broker
//! moves them to `submitted` and hands back each party's details with its number still
//! **sealed**. Only the Settlement app holds the key to open it, and does so only to
//! write the transaction file. It then reports the file as written, or releases the
//! batch (the instructions go back to `pending`) if it couldn't write it.
//!
//! | Method | Path (Broker, needs the settlement token) | What                       |
//! |--------|-------------------------------------------|----------------------------|
//! | GET    | `/settlement`                             | [`Overview`]               |
//! | POST   | `/settlement/batches`                     | [`ClaimRequest`] → [`Claim`] |
//! | POST   | `/settlement/batches/{id}/written`        | [`BatchWritten`] → [`Batch`] |
//! | POST   | `/settlement/batches/{id}/release`        | [`BatchReleased`] → [`Batch`] |
//! | GET    | `/settlement/reseal`                      | [`ResealList`]: numbers sealed under an old reference |
//! | POST   | `/settlement/reseal`                      | [`ResealList`] → [`Resealed`]: swap in the new seals |

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    accounts::{AccountDetails, AccountKind},
    instructions::{Instruction, Rail},
};

/// The header the Settlement app sends its token in: `Authorization: Bearer <token>`.
pub const AUTH_SCHEME: &str = "Bearer";

/// Largest batch the Broker hands out at once.
pub const MAX_BATCH: i64 = 500;

/// Body of `POST /settlement/batches`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimRequest {
    pub rail: Rail,
    /// At most this many instructions (default and maximum [`MAX_BATCH`]).
    #[serde(default)]
    pub limit: Option<i64>,
    /// The claiming app's outbox ([`is_outbox_id`]): only an app with it finishes the
    /// batch. The Settlement app always gives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbox: Option<String>,
}

/// An outbox's id: "O-" and 16 lowercase hex digits, kept in the outbox itself.
pub fn is_outbox_id(id: &str) -> bool {
    id.strip_prefix("O-").is_some_and(|hex| {
        hex.len() == 16
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// One side of an instruction, with what's needed to write it into a file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettlementParty {
    pub account_ref: String,
    pub name: String,
    pub kind: AccountKind,
    pub details: AccountDetails,
    /// The account number, IBAN or card number, sealed (base64). For a bill, the
    /// biller's own bank account number; empty for a bill paid by check (there's none).
    pub number_sealed: String,
    /// The reference `number_sealed` is bound to: it opens only with it. That's
    /// `account_ref`, except for a bill (`biller:<id>`, the biller's) and an account
    /// renamed from ACC- to EXT- that Settlement hasn't re-sealed yet (its old reference).
    pub sealed_ref: String,
    /// Bill only: the customer's account number with the biller, sealed and bound to
    /// `account_ref`.
    #[serde(default)]
    pub customer_number_sealed: Option<String>,
    /// Bill only: the biller's name and mailing address, where a check goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payee: Option<CheckPayee>,
}

/// Who a check is made out to, and where it's mailed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckPayee {
    pub name: String,
    pub address: crate::billers::MailingAddress,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettlementItem {
    pub instruction: Instruction,
    pub debtor: SettlementParty,
    pub creditor: SettlementParty,
    /// The Broker's bindings of the three (see [`party_binding_input`],
    /// [`instruction_binding_input`]): the Settlement app checks them before it writes a
    /// file, with `BINDING_KEY`.
    #[serde(default)]
    pub bindings: ItemBindings,
}

/// Bindings (base64), each made with `BINDING_KEY` when the Broker wrote what it binds.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ItemBindings {
    pub instruction: String,
    pub debtor: String,
    pub creditor: String,
}

/// What a party's binding is a MAC of, and of which kind.
pub const PARTY_BINDING: &str = "payment-system/binding/party/v1";
/// What an instruction's binding is a MAC of, and of which kind.
pub const INSTRUCTION_BINDING: &str = "payment-system/binding/instruction/v1";

/// The bytes a party's binding covers: everything a file is written from (its reference,
/// name, kind, routing and other details, the sealed numbers and the reference they're
/// sealed to, and a bill's payee), as JSON.
pub fn party_binding_input(party: &SettlementParty) -> Vec<u8> {
    serde_json::to_vec(party).expect("a party serializes")
}

/// The parts of an instruction that say who pays whom, how much and how: what its
/// binding covers. Not its status, batch or results, which change as it's settled.
#[derive(Serialize)]
struct BoundInstruction<'a> {
    id: i64,
    kind: crate::instructions::InstructionKind,
    amount_minor: i64,
    currency: &'a str,
    debtor_account: &'a str,
    creditor_account: &'a str,
    reference: &'a str,
    rail: Rail,
    fx: &'a Option<crate::fx::FxDetails>,
    submitted_by: &'a str,
}

/// The bytes an instruction's binding covers (see `BoundInstruction`), as JSON.
pub fn instruction_binding_input(i: &Instruction) -> Vec<u8> {
    serde_json::to_vec(&BoundInstruction {
        id: i.id,
        kind: i.kind,
        amount_minor: i.amount_minor,
        currency: &i.currency,
        debtor_account: &i.debtor_account,
        creditor_account: &i.creditor_account,
        reference: &i.reference,
        rail: i.rail,
        fx: &i.fx,
        submitted_by: &i.submitted_by,
    })
    .expect("an instruction serializes")
}

/// A pending instruction left out of the batch, and why (e.g. an account was frozen
/// since it was created). It stays pending.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skipped {
    pub instruction_id: i64,
    pub reason: String,
}

/// Response of `POST /settlement/batches`. `batch` is `None` when there was nothing to
/// send.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claim {
    pub batch: Option<Batch>,
    pub items: Vec<SettlementItem>,
    pub skipped: Vec<Skipped>,
}

/// ```text
/// claimed ──▶ written    (the file is in the outbox)
///    └──────▶ released   (couldn't write it; its instructions went back to pending)
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BatchStatus {
    Claimed,
    Written,
    Released,
}

impl BatchStatus {
    pub const ALL: [Self; 3] = [Self::Claimed, Self::Written, Self::Released];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claimed => "claimed",
            Self::Written => "written",
            Self::Released => "released",
        }
    }
}

string_enum!(BatchStatus, "batch status");

/// A settlement batch: one transaction file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Batch {
    pub id: i64,
    pub rail: Rail,
    pub status: BatchStatus,
    pub instruction_count: i64,
    /// Total amount per currency.
    pub totals: Vec<CurrencyTotal>,
    /// Set once written: the file's name in the outbox and its SHA-256 (hex).
    pub file_name: Option<String>,
    pub file_sha256: Option<String>,
    /// Set when released: why the file couldn't be written.
    pub error: Option<String>,
    /// Sent to the correspondent bank: its id for the file.
    #[serde(default)]
    pub correspondent_file_id: Option<String>,
    /// The outbox of the app that claimed it, if it named one.
    #[serde(default)]
    pub outbox: Option<String>,
    /// Finished by an admin, for an outbox that was gone (no file details then).
    #[serde(default)]
    pub by_hand: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurrencyTotal {
    pub currency: String,
    pub amount_minor: i64,
}

/// Body of `POST /settlement/batches/{id}/written`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchWritten {
    pub file_name: String,
    pub file_sha256: String,
    /// Bacs, SEPA and wires: the correspondent's id for the file it accepted, to ask it
    /// for the results. Required on those rails, refused on the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correspondent_file_id: Option<String>,
    /// The caller's outbox: it must be the one that claimed the batch, if one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbox: Option<String>,
}

/// Body of `POST /settlement/batches/{id}/release`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchReleased {
    pub error: String,
    /// The caller's outbox, as for [`BatchWritten`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbox: Option<String>,
}

/// How long a batch must have been claimed before an admin may finish it by hand: far
/// longer than writing and sending a file takes, so its outbox isn't still at work.
pub const FINISH_BY_HAND_AFTER_MINUTES: i64 = 10;

/// Body of `POST /settlement/batches/{id}/finish`: an admin finishes, by hand, a batch
/// claimed by another outbox (one that's gone, so nothing else can).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchFinish {
    pub action: FinishAction,
    /// The outbox it was claimed by: it must still be, so nothing changed meanwhile.
    pub claimed_by: String,
    /// Why, in the admin's words (required).
    pub reason: String,
    /// Written, abroad: the file the correspondent has, and its id there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correspondent_file_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishAction {
    /// Nothing was sent: its instructions go back to pending.
    Release,
    /// It was sent: the bank's answers are recorded as for any written batch.
    Written,
}

/// `GET /settlement/batches/{id}`: one batch and what's in it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchDetail {
    pub batch: Batch,
    /// Its entries, by instruction id. Empty once released: they went back to pending.
    pub entries: Vec<BatchEntry>,
}

/// One instruction in a batch, as the batch page shows it: no sealed numbers, only
/// what's already masked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchEntry {
    pub instruction: crate::instructions::Instruction,
    /// e.g. "ACC-00000001 · Jane Doe · Checking XXXXXX0001 · USD"; the reference alone if
    /// the account is gone.
    pub debtor: String,
    pub creditor: String,
}

/// Response of `GET /settlement`: what's waiting, and the latest batches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Overview {
    /// Which key pair the Broker seals with (16 hex digits), so the Settlement app can
    /// tell if its private key doesn't match.
    pub seal_key_id: String,
    /// Pending instructions per rail (rails with none are left out).
    pub pending: Vec<RailCount>,
    /// Newest first.
    pub batches: Vec<Batch>,
    /// Every batch still claimed (newest first), however old, so ones left behind by a
    /// crash or a lost answer can be finished.
    #[serde(default)]
    pub claimed: Vec<Batch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RailCount {
    pub rail: Rail,
    pub count: i64,
}

impl Overview {
    pub fn pending_on(&self, rail: Rail) -> i64 {
        self.pending
            .iter()
            .filter(|c| c.rail == rail)
            .map(|c| c.count)
            .sum()
    }
}

/// One account whose number is still sealed under an old reference (`GET` and `POST
/// /settlement/reseal`): `number_sealed` is bound to `sealed_ref`. In a `POST`, it's the
/// new seal, bound to `account_ref`, with the old `sealed_ref` it replaces.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResealItem {
    pub account_ref: String,
    pub sealed_ref: String,
    pub number_sealed: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResealList {
    pub items: Vec<ResealItem>,
}

/// Response of `POST /settlement/reseal`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resealed {
    pub count: usize,
}

// ---- Key rotation (`GET` and `POST /settlement/rotation`) ----

/// Where a sealed number lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RotationTable {
    /// ACC-: the Bank's own deposits and cards.
    Bank,
    /// EXT-: payees elsewhere.
    External,
    /// BIL-: bills (the customer number with the biller).
    Billing,
    /// A biller's own bank account.
    Biller,
}

/// `GET /settlement/rotation`: what still uses a retired key. Every number sealed with a
/// key other than `seal_key`; and, when the stored fingerprints use `fingerprint_active`
/// but the Broker's key is `fingerprint_key`, every fingerprint (they all move at once).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RotationList {
    /// The id of the key the Broker seals with (`SEAL_PUBLIC_KEY`).
    pub seal_key: String,
    /// The id of the key the stored fingerprints were made with.
    pub fingerprint_active: String,
    /// The id of the Broker's `FINGERPRINT_KEY`: where they're to move.
    pub fingerprint_key: String,
    /// The key the stored fingerprints use is lost (the Broker was started with
    /// `FINGERPRINT_KEY_LOST` naming it): they can't be checked, so each item lists one
    /// prefix, the identity the Broker would take of that account today, and only an
    /// admin's `settlement-app recover-fingerprints` makes them again.
    #[serde(default)]
    pub recover: bool,
    pub items: Vec<RotationItem>,
}

impl RotationList {
    pub fn fingerprints_move(&self) -> bool {
        self.fingerprint_active != self.fingerprint_key
    }
}

/// One sealed number, and what it needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RotationItem {
    pub table: RotationTable,
    /// The account reference, or the biller's id.
    pub key: String,
    /// What the seal is bound to: the account reference (an external account's may be an
    /// older one), or `biller:<id>`.
    pub sealed_for: String,
    /// Base64, as stored.
    pub number_sealed: String,
    /// Sealed with a retired key: to be sealed again with `seal_key`.
    pub reseal: bool,
    /// When fingerprints move: the stored fingerprint (base64), and what the identity it
    /// was taken of may start with (the number follows). Exactly one prefix gives the
    /// stored fingerprint with the active key; that one makes the new fingerprint.
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub prefixes: Vec<String>,
    /// A payee at this Bank: its book fingerprint (base64), taken of `bank:` + the number.
    pub book_fingerprint: Option<String>,
}

/// `POST /settlement/rotation`: every item listed, done. The Broker checks it's exactly
/// what's still waiting (else 409: fetch the list again) and swaps it all in at once.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RotationDone {
    /// The keys it was done for, as listed.
    pub seal_key: String,
    pub fingerprint_active: String,
    pub fingerprint_key: String,
    /// Made by `recover-fingerprints` from a list with `recover` set.
    #[serde(default)]
    pub recover: bool,
    pub items: Vec<RotatedItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RotatedItem {
    pub table: RotationTable,
    pub key: String,
    /// The new seal (base64), bound to the account reference (or `biller:<id>`): when it
    /// was to be sealed again.
    pub number_sealed: Option<String>,
    /// The new fingerprint (base64), when fingerprints move.
    pub fingerprint: Option<String>,
    pub book_fingerprint: Option<String>,
}

/// Response of `POST /settlement/rotation`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rotated {
    pub resealed: usize,
    pub fingerprinted: usize,
}

/// `GET /settlement/nostro?since=`: what the ledger moved through the Bank's nostro
/// accounts at the correspondent since then, to check against its statement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NostroLedger {
    /// Oldest first.
    pub lines: Vec<NostroLine>,
    /// More than [`MAX_NOSTRO_LINES`]: the rest are left out.
    pub truncated: bool,
    /// Every payment abroad's quote less what its currency cost, in USD cents, since the
    /// ledger began: positive, a gain.
    pub fx_gain_loss_minor: i64,
}

/// One payment abroad's movement through a nostro account, signed as the correspondent's
/// statement signs it: negative, money out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NostroLine {
    pub at: DateTime<Utc>,
    pub instruction_id: i64,
    pub currency: String,
    pub amount_minor: i64,
}

/// The most lines `GET /settlement/nostro` returns.
pub const MAX_NOSTRO_LINES: i64 = 10_000;

#[cfg(test)]
mod outbox_id_tests {
    use super::is_outbox_id;

    #[test]
    fn outbox_ids() {
        assert!(is_outbox_id("O-0123456789abcdef"));
        for bad in [
            "O-0123456789ABCDEF",
            "O-0123456789abcde",
            "X-0123456789abcdef",
            "",
            "O-",
        ] {
            assert!(!is_outbox_id(bad), "{bad}");
        }
    }
}
