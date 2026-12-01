//! Payment instructions: the Broker's core record, shared by the Broker (which stores
//! them) and the web apps (which create and display them).
//!
//! Every instruction moves money from a debtor account to a creditor account:
//! - **payment**: paying someone, e.g. a customer paying a merchant.
//! - **transfer**: moving money between two accounts.
//! - **disbursement**: paying money out, e.g. a refund, payroll or loan payout.
//! - **bill payment**: a Bank deposit (ACC-) paying a bill (BIL-), or one of the Bank's own
//!   credit cards (by book).
//!
//! Amounts are whole numbers of the currency's minor unit (cents for USD), never
//! floating point, so there's no rounding.
//!
//! Each instruction travels on one payment [`Rail`], decided by its two accounts (the
//! rules: `services/broker/src/account_checks.rs`). Each has a payment date (see
//! [`crate::dates`]): a book transfer between two of the Bank's own accounts is posted on
//! it; every other rail is sent to the banks in its transaction file by the Settlement
//! app, once its window opens.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

/// Largest accepted amount in minor units (just under 10 billion units of a
/// two-decimal currency). Guards against typos and overflow.
pub const MAX_AMOUNT_MINOR: i64 = 999_999_999_999;
/// Longest account identifier (generous: an IBAN is at most 34 characters).
pub const MAX_ACCOUNT_LEN: usize = 64;
/// Longest free-text reference (the SEPA remittance-information limit).
pub const MAX_REFERENCE_LEN: usize = 140;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionKind {
    Payment,
    Transfer,
    Disbursement,
    BillPayment,
}

impl InstructionKind {
    pub const ALL: [Self; 4] = [
        Self::Payment,
        Self::Transfer,
        Self::Disbursement,
        Self::BillPayment,
    ];

    /// The lowercase name used in JSON, URLs and the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Payment => "payment",
            Self::Transfer => "transfer",
            Self::Disbursement => "disbursement",
            Self::BillPayment => "bill_payment",
        }
    }

    /// For people: "bill payment".
    pub fn label(self) -> &'static str {
        match self {
            Self::Payment => "payment",
            Self::Transfer => "transfer",
            Self::Disbursement => "disbursement",
            Self::BillPayment => "bill payment",
        }
    }

    /// The plural naming its own collection in the Broker's API: `/v1/payments`.
    pub fn plural(self) -> &'static str {
        match self {
            Self::Payment => "payments",
            Self::Transfer => "transfers",
            Self::Disbursement => "disbursements",
            Self::BillPayment => "bill-payments",
        }
    }
}

/// Lifecycle:
///
/// ```text
/// pending ──(file written by Settlement)──▶ submitted ──(bank result)──▶ completed / failed
///    ├──▶ completed   (a book transfer, posted on its payment date)
///    ├──▶ failed      (not enough money, or its accounts no longer usable, as it's sent)
///    └──▶ cancelled   (only before its window opens: see `dates`)
/// ```
///
/// Completed, failed and cancelled are final: those instructions never change. The
/// Broker itself moves pending to completed or failed as payments are sent; through the
/// API, pending only becomes cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstructionStatus {
    Pending,
    Submitted,
    Completed,
    Failed,
    Cancelled,
}

impl InstructionStatus {
    pub const ALL: [Self; 5] = [
        Self::Pending,
        Self::Submitted,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Submitted => "submitted",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_final(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// Whether an instruction in this state may move to `next`.
    pub fn can_become(self, next: Self) -> bool {
        use InstructionStatus::*;
        matches!(
            (self, next),
            (Pending, Submitted)
                | (Pending, Cancelled)
                | (Submitted, Completed)
                | (Submitted, Failed)
        )
    }

    /// The states an instruction must be in to move to `next`.
    pub fn allowed_from(next: Self) -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|from| from.can_become(next))
            .collect()
    }
}

/// How an instruction reaches the banks, and so which transaction file it goes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Rail {
    /// Between two of the Bank's own accounts: booked on its payment date, no file.
    Book,
    /// To or from a US bank account, or to a biller: a NACHA file.
    Ach,
    /// To a UK bank account: a Bacs Standard 18 file.
    Bacs,
    /// To an EU bank account: an ISO 20022 pain.001 file.
    Sepa,
    /// To or from a card issued elsewhere, before cards became bills: a card batch (CSV).
    /// Kept for the history of those instructions; nothing new goes on it, and it has no
    /// file any more.
    Card,
    /// To a bank account abroad, in its own currency: a cross-border pain.001 to the
    /// correspondent, who sends it on over SWIFT.
    Wire,
    /// To a biller with no bank details yet: a check mailed to its address, from a check
    /// file (CSV) a person prints and posts, then records the result of.
    Check,
}

impl Rail {
    pub const ALL: [Self; 7] = [
        Self::Book,
        Self::Ach,
        Self::Bacs,
        Self::Sepa,
        Self::Card,
        Self::Wire,
        Self::Check,
    ];
    /// The rails the Settlement app writes files for.
    pub const FILED: [Self; 5] = [Self::Ach, Self::Bacs, Self::Sepa, Self::Wire, Self::Check];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Book => "book",
            Self::Ach => "ach",
            Self::Bacs => "bacs",
            Self::Sepa => "sepa",
            Self::Card => "card",
            Self::Wire => "wire",
            Self::Check => "check",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Book => "Book",
            Self::Ach => "ACH",
            Self::Bacs => "Bacs",
            Self::Sepa => "SEPA",
            Self::Card => "Card",
            Self::Wire => "Wire",
            Self::Check => "Check",
        }
    }

    /// The transaction file it's sent in.
    pub fn file_format(self) -> &'static str {
        match self {
            Self::Book => "None (booked on its date)",
            Self::Ach => "NACHA",
            Self::Bacs => "Bacs Standard 18",
            Self::Sepa => "ISO 20022 pain.001",
            Self::Card => "Card batch (CSV)",
            Self::Wire => "ISO 20022 pain.001 (cross-border)",
            Self::Check => "Check file (CSV)",
        }
    }

    /// Whether its files go to the correspondent bank (who answers for each payment)
    /// rather than straight to the outbox.
    pub fn via_correspondent(self) -> bool {
        matches!(self, Self::Bacs | Self::Sepa | Self::Wire)
    }

    /// Whether it goes to a bank in a file (everything but book transfers; the card rail's
    /// instructions did, before it closed).
    pub fn is_filed(self) -> bool {
        self != Self::Book
    }

    /// The largest amount, in minor units, one instruction on this rail may carry: the
    /// size of the file's amount field, or the scheme's limit.
    pub fn max_amount_minor(self) -> i64 {
        match self {
            // NACHA amounts are 10 digits of cents: $99,999,999.99.
            Self::Ach => 9_999_999_999,
            // Bacs allows at most £20 million per payment.
            Self::Bacs => 2_000_000_000,
            // SEPA credit transfers go up to €999,999,999.99.
            Self::Sepa => 99_999_999_999,
            // A wire's limit is set in US dollars (`WIRE_LIMIT_USD`) and checked by the
            // Broker against the quote; this is only the field's own limit.
            // The largest check the Bank writes: $999,999.99.
            Self::Check => 99_999_999,
            Self::Book | Self::Card | Self::Wire => MAX_AMOUNT_MINOR,
        }
    }
}

string_enum!(InstructionKind, "kind");
string_enum!(InstructionStatus, "status");
string_enum!(Rail, "rail");

/// A stored instruction, as the Broker returns it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instruction {
    pub id: i64,
    pub kind: InstructionKind,
    pub status: InstructionStatus,
    pub amount_minor: i64,
    pub currency: String,
    pub debtor_account: String,
    pub creditor_account: String,
    pub reference: String,
    /// Decided by the two accounts when the instruction is created.
    pub rail: Rail,
    /// The settlement batch (transaction file) it was sent in, once submitted.
    pub batch_id: Option<i64>,
    /// The day it's to arrive: a weekday (see [`crate::dates`]).
    pub payment_date: NaiveDate,
    /// The day it enters its window: from then on it's being sent, and can't change.
    pub sends_on: NaiveDate,
    /// Paid in another currency than the account it came from: what left that account,
    /// and the quote behind the rate. `amount_minor` is what the payee receives. Until
    /// the payment is sent (`rate_fixed`), it's the estimate it was made with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx: Option<crate::fx::FxDetails>,
    /// A payment abroad whose rate was fixed when it was sent.
    #[serde(default)]
    pub rate_fixed: bool,
    /// Failed: why, when the bank said, or there wasn't the money when it was sent;
    /// cancelled by the Bank itself: why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    /// A payment abroad that completed: what its currency cost the Bank, at the
    /// correspondent's rate (see `correspondent::Conversion`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled: Option<crate::correspondent::Conversion>,
    /// Who submitted it: an Identity user name, from their identity token.
    pub submitted_by: String,
    /// Paid by book to someone at this Bank (the creditor is their EXT- payee entry):
    /// the deposit account it went into. Shown only to that account's owner and admins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_into: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Instruction {
    /// Whether it can still be cancelled or changed on `today`: pending, and its window
    /// (`sends_on`) not open yet. From then on it's being sent (see `dates`).
    pub fn changeable(&self, today: NaiveDate) -> bool {
        self.status == InstructionStatus::Pending && self.sends_on > today
    }
}

/// Where instructions of some kinds are created, listed and cancelled: one kind's own
/// collection (`/v1/payments`), or `/v1/instructions`, payments and transfers together,
/// where the Broker works out which one a new instruction is (a transfer between two
/// accounts with the same owner, a payment otherwise).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collection {
    Of(InstructionKind),
    Instructions,
}

impl Collection {
    /// Every collection, each kind's own first.
    pub const ALL: [Self; 5] = [
        Self::Of(InstructionKind::Payment),
        Self::Of(InstructionKind::Transfer),
        Self::Of(InstructionKind::Disbursement),
        Self::Of(InstructionKind::BillPayment),
        Self::Instructions,
    ];

    /// Its path under `/v1/`: "payments", …, "instructions".
    pub fn path(self) -> &'static str {
        match self {
            Self::Of(k) => k.plural(),
            Self::Instructions => "instructions",
        }
    }

    /// The kinds it holds.
    pub fn kinds(self) -> &'static [InstructionKind] {
        use InstructionKind::*;
        match self {
            Self::Of(Payment) => &[Payment],
            Self::Of(Transfer) => &[Transfer],
            Self::Of(Disbursement) => &[Disbursement],
            Self::Of(BillPayment) => &[BillPayment],
            Self::Instructions => &[Payment, Transfer],
        }
    }

    pub fn holds(self, kind: InstructionKind) -> bool {
        self.kinds().contains(&kind)
    }
}

/// An instruction to create, kind included. It travels as a [`NewTransaction`] to its
/// kind's own path (`POST /v1/payments`, …), which supplies the kind.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewInstruction {
    pub kind: InstructionKind,
    pub amount_minor: i64,
    /// ISO 4217 code, e.g. "USD". Lowercase is accepted and normalized.
    pub currency: String,
    /// Reference of the account the money comes from, e.g. "ACC-00001001".
    pub debtor_account: String,
    /// Reference of the account the money goes to.
    pub creditor_account: String,
    #[serde(default)]
    pub reference: String,
    /// A foreign payment's quote (`POST /v1/fx/quotes`): the estimate it's made with
    /// (the rate is fixed when it's sent), and the amount and currency must be the
    /// quote's target.
    #[serde(default)]
    pub fx_quote_id: Option<String>,
    /// The day it's to arrive: a weekday, no earlier than [`crate::dates::earliest`].
    /// None: the earliest.
    #[serde(default)]
    pub payment_date: Option<NaiveDate>,
}

impl NewInstruction {
    /// Trim and normalize the fields, then check them. The Broker enforces this on every
    /// create; the web apps can call it too, to check a form before sending it.
    pub fn normalized(mut self) -> Result<Self, String> {
        self.currency = self.currency.trim().to_ascii_uppercase();
        self.debtor_account = self.debtor_account.trim().to_string();
        self.creditor_account = self.creditor_account.trim().to_string();
        self.reference = self.reference.trim().to_string();
        self.fx_quote_id = self
            .fx_quote_id
            .map(|q| q.trim().to_string())
            .filter(|q| !q.is_empty());
        if let Some(q) = &self.fx_quote_id
            && !crate::fx::is_quote_id(q)
        {
            return Err("fx_quote_id isn't a quote id".into());
        }

        if self.amount_minor <= 0 {
            return Err("amount must be greater than zero".into());
        }
        if self.amount_minor > MAX_AMOUNT_MINOR {
            return Err(format!(
                "amount must be at most {MAX_AMOUNT_MINOR} (in minor units)"
            ));
        }
        check_currency(&self.currency)?;
        check_account("debtor_account", &self.debtor_account)?;
        check_account("creditor_account", &self.creditor_account)?;
        if self.debtor_account == self.creditor_account {
            return Err("debtor and creditor accounts must be different".into());
        }
        if self.reference.chars().count() > MAX_REFERENCE_LEN {
            return Err(format!(
                "reference must be at most {MAX_REFERENCE_LEN} characters"
            ));
        }
        Ok(self)
    }
}

/// **Idempotency.** Every request that creates an instruction carries an
/// `Idempotency-Key` header: one random key per thing the person means to do (a UUID, or
/// [`new_idempotency_key`]). Sent again with the same key and the same request, the
/// Broker answers with the instruction it already made (200, `Idempotent-Replayed:
/// true`) instead of making a second: a retry after a lost answer, or a form submitted
/// twice, can't pay twice. The same key with a different request is refused (409).
/// Keys are per person, and kept for good.
pub const IDEMPOTENCY_HEADER: &str = "idempotency-key";

/// The header on an answer that's a replay of an earlier request.
pub const REPLAYED_HEADER: &str = "idempotent-replayed";

/// A new idempotency key: 32 random hex digits (128 bits).
pub fn new_idempotency_key() -> String {
    let (a, b) = (
        getrandom::u64().expect("the OS random number generator"),
        getrandom::u64().expect("the OS random number generator"),
    );
    format!("{a:016x}{b:016x}")
}

/// Whether `key` may be an idempotency key: 16 to 64 letters, digits, `-` or `_` (a UUID
/// fits), so it's hard to reuse one by accident.
pub fn valid_idempotency_key(key: &str) -> bool {
    (16..=64).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Body of `POST /v1/{payments|transfers|disbursements}`. There's no `kind`: the path is
/// the kind, and a body that names one anyway is refused rather than quietly ignored.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTransaction {
    pub amount_minor: i64,
    pub currency: String,
    pub debtor_account: String,
    pub creditor_account: String,
    #[serde(default)]
    pub reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_quote_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_date: Option<NaiveDate>,
}

impl NewTransaction {
    /// The instruction this body asks for, sent to `kind`'s path.
    pub fn of_kind(self, kind: InstructionKind) -> NewInstruction {
        NewInstruction {
            kind,
            amount_minor: self.amount_minor,
            currency: self.currency,
            debtor_account: self.debtor_account,
            creditor_account: self.creditor_account,
            reference: self.reference,
            fx_quote_id: self.fx_quote_id,
            payment_date: self.payment_date,
        }
    }
}

impl From<&NewInstruction> for NewTransaction {
    fn from(n: &NewInstruction) -> Self {
        Self {
            amount_minor: n.amount_minor,
            currency: n.currency.clone(),
            debtor_account: n.debtor_account.clone(),
            creditor_account: n.creditor_account.clone(),
            reference: n.reference.clone(),
            fx_quote_id: n.fx_quote_id.clone(),
            payment_date: n.payment_date,
        }
    }
}

/// An account reference must be 1–64 characters.
pub(crate) fn check_account(field: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if value.chars().count() > MAX_ACCOUNT_LEN {
        return Err(format!(
            "{field} must be at most {MAX_ACCOUNT_LEN} characters"
        ));
    }
    Ok(())
}

/// Shared with accounts: a currency must be a 3-letter uppercase ISO 4217 code.
pub(crate) fn check_currency(currency: &str) -> Result<(), String> {
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err("currency must be a 3-letter ISO 4217 code, e.g. USD".into());
    }
    Ok(())
}

/// `POST /v1/{type}/{id}/change`: a new amount, a new payment date, or both, for a
/// pending instruction whose window hasn't opened (see [`Instruction::changeable`]).
/// Nothing else about it can change: its accounts, currency and reference stay.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstructionChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_minor: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_date: Option<NaiveDate>,
}

/// Body of `POST /v1/transactions/{id}/result`: the bank's answer, `completed` or
/// `failed` (the Settlement app only).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusChange {
    pub status: InstructionStatus,
    /// Why it failed, in the bank's words ("account closed"). Only with `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A payment abroad that completed: what the correspondent charged for its currency.
    /// Required then, and only then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversion: Option<crate::correspondent::Conversion>,
}

/// The longest failure reason kept.
pub const MAX_REASON_LEN: usize = 200;

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> NewInstruction {
        NewInstruction {
            kind: InstructionKind::Payment,
            amount_minor: 12_550,
            currency: " usd ".into(),
            debtor_account: " ACC-1 ".into(),
            creditor_account: "ACC-2".into(),
            reference: " Invoice 42 ".into(),
            fx_quote_id: None,
            payment_date: None,
        }
    }

    #[test]
    fn normalizes_valid_input() {
        let n = valid().normalized().unwrap();
        assert_eq!(n.currency, "USD");
        assert_eq!(n.debtor_account, "ACC-1");
        assert_eq!(n.reference, "Invoice 42");
    }

    #[test]
    fn rejects_bad_input() {
        let cases: [fn(&mut NewInstruction); 7] = [
            |n| n.amount_minor = 0,
            |n| n.amount_minor = -5,
            |n| n.amount_minor = MAX_AMOUNT_MINOR + 1,
            |n| n.currency = "US".into(),
            |n| n.currency = "U5D".into(),
            |n| n.debtor_account = "   ".into(),
            |n| n.creditor_account = "ACC-1".into(), // same as debtor after trimming
        ];
        for (i, break_it) in cases.into_iter().enumerate() {
            let mut n = valid();
            break_it(&mut n);
            assert!(n.normalized().is_err(), "case {i} should be rejected");
        }
    }

    #[test]
    fn lifecycle() {
        use InstructionStatus::*;
        assert!(Pending.can_become(Submitted));
        assert!(Pending.can_become(Cancelled));
        assert!(!Pending.can_become(Completed), "a file must be sent first");
        assert!(!Pending.can_become(Failed));
        assert!(Submitted.can_become(Completed));
        assert!(Submitted.can_become(Failed));
        assert!(!Submitted.can_become(Cancelled), "already sent to the bank");
        for done in [Completed, Failed, Cancelled] {
            assert!(done.is_final());
            for next in InstructionStatus::ALL {
                assert!(!done.can_become(next), "{done} -> {next} should be refused");
            }
        }
        assert!(!Pending.is_final() && !Submitted.is_final());
        assert_eq!(InstructionStatus::allowed_from(Completed), vec![Submitted]);
    }

    #[test]
    fn rails() {
        assert!(!Rail::Book.is_filed());
        assert!(Rail::FILED.iter().all(|r| r.is_filed()));
        assert!(
            !Rail::FILED.contains(&Rail::Card),
            "cards are bills: no card files"
        );
        for r in Rail::ALL {
            assert_eq!(r.as_str().parse::<Rail>().unwrap(), r);
            assert!(r.max_amount_minor() <= MAX_AMOUNT_MINOR);
        }
    }

    #[test]
    fn names_round_trip() {
        for k in InstructionKind::ALL {
            assert_eq!(k.as_str().parse::<InstructionKind>().unwrap(), k);
        }
        for s in InstructionStatus::ALL {
            assert_eq!(s.as_str().parse::<InstructionStatus>().unwrap(), s);
        }
        assert!("refund".parse::<InstructionKind>().is_err());
    }

    #[test]
    fn plurals_are_distinct_paths() {
        let plurals: Vec<_> = InstructionKind::ALL.iter().map(|k| k.plural()).collect();
        assert_eq!(
            plurals,
            ["payments", "transfers", "disbursements", "bill-payments"]
        );
        assert_eq!(
            serde_json::to_string(&InstructionKind::BillPayment).unwrap(),
            "\"bill_payment\""
        );
    }

    #[test]
    fn typed_body_takes_its_kind_from_the_path() {
        let body: NewTransaction = serde_json::from_str(
            r#"{"amount_minor": 5, "currency": "USD", "debtor_account": "A", "creditor_account": "B"}"#,
        )
        .unwrap();
        let n = body.of_kind(InstructionKind::Transfer);
        assert_eq!(n.kind, InstructionKind::Transfer);
        assert_eq!(n.reference, "");
        assert_eq!(NewTransaction::from(&n).amount_minor, 5);
    }

    #[test]
    fn typed_body_refuses_a_kind() {
        let r = serde_json::from_str::<NewTransaction>(
            r#"{"kind": "payment", "amount_minor": 5, "currency": "USD", "debtor_account": "A", "creditor_account": "B"}"#,
        );
        assert!(r.is_err());
    }
}
