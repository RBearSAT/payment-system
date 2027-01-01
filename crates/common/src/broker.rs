//! The Broker's API types and a typed client for calling it.
//!
//! The Broker serializes these types and the web apps deserialize the same ones,
//! so the two sides can't drift apart.

use std::{error::Error as _, fmt, sync::Arc, time::Duration};

use reqwest::{StatusCode, header::AUTHORIZATION};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use crate::{
    accounts::{
        Account, AccountFamily, AccountOwnerChange, AccountStatus, AccountStatusChange,
        NewBankAccount, NewBillingAccount, NewExternalAccount,
    },
    billers::{Biller, BillerChange, BillerList, BillerMerge, NewBiller},
    instructions::{Collection, Instruction, InstructionKind, InstructionStatus, NewTransaction},
};

/// Response of the Broker's `GET /status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerStatus {
    pub service: String,
    pub version: String,
    /// The Broker's host: its pod name in Kubernetes.
    pub hostname: String,
    pub database: DatabaseStatus,
}

/// The Broker's view of its database connection, measured during the status request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseStatus {
    pub connected: bool,
    /// Where the Broker connects, e.g. "db:5432/payments" (no credentials).
    pub target: String,
    pub latency_ms: Option<f64>,
    pub server_version: Option<String>,
    pub error: Option<String>,
}

/// Response of the Broker's `GET /summary`: headline numbers for the Money hub,
/// counted in the database.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Summary {
    pub instructions: Vec<InstructionCount>,
    /// Total amount of completed instructions, per kind and currency.
    pub completed_volumes: Vec<CompletedVolume>,
    pub accounts: Vec<AccountCount>,
    /// Transaction files the Settlement app has written.
    pub files_written: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstructionCount {
    pub kind: InstructionKind,
    pub status: InstructionStatus,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletedVolume {
    pub kind: InstructionKind,
    pub currency: String,
    pub amount_minor: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountCount {
    pub family: AccountFamily,
    pub status: AccountStatus,
    pub count: i64,
}

impl Summary {
    /// Instructions of `kind` with `status` (0 if none).
    pub fn count(&self, kind: InstructionKind, status: InstructionStatus) -> i64 {
        self.instructions
            .iter()
            .filter(|c| c.kind == kind && c.status == status)
            .map(|c| c.count)
            .sum()
    }

    /// Instructions of any kind with `status`.
    pub fn status_count(&self, status: InstructionStatus) -> i64 {
        self.instructions
            .iter()
            .filter(|c| c.status == status)
            .map(|c| c.count)
            .sum()
    }

    /// Accounts with `status` (0 if none), in `family` or any.
    pub fn account_count(&self, family: Option<AccountFamily>, status: AccountStatus) -> i64 {
        self.accounts
            .iter()
            .filter(|c| c.status == status && family.is_none_or(|f| f == c.family))
            .map(|c| c.count)
            .sum()
    }

    /// Completed volumes of `kind`, one per currency, sorted by currency.
    pub fn volumes(&self, kind: InstructionKind) -> Vec<&CompletedVolume> {
        let mut v: Vec<_> = self
            .completed_volumes
            .iter()
            .filter(|v| v.kind == kind)
            .collect();
        v.sort_by(|a, b| a.currency.cmp(&b.currency));
        v
    }
}

/// One row of the Broker's audit log (`GET /audit`): who changed what, and when.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub at: chrono::DateTime<chrono::Utc>,
    /// The person signed in to the web app.
    pub actor: String,
    /// "instruction", "account", "external-account", "money" or "settlement".
    pub via: String,
    /// e.g. "instruction.create".
    pub action: String,
    /// e.g. "instruction 12".
    pub target: String,
    pub detail: String,
    /// The request that made the change (see [`crate::request_id`]); none for rows from
    /// before request IDs, or made by the Broker itself.
    #[serde(default)]
    pub request_id: Option<String>,
}

/// What went wrong calling the Broker.
#[derive(Debug)]
pub enum BrokerError {
    /// The Broker refused the request (400 invalid, 409 conflict). The message is the
    /// Broker's own explanation and is safe to show to users.
    Rejected(String),
    NotFound,
    /// Couldn't reach the Broker, or it (or its database) failed.
    Unavailable(String),
    /// Too many sign-in attempts (429): the message says how long to wait.
    TooManyAttempts(String),
}

impl fmt::Display for BrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(msg) | Self::Unavailable(msg) | Self::TooManyAttempts(msg) => {
                f.write_str(msg)
            }
            Self::NotFound => f.write_str("not found"),
        }
    }
}

impl std::error::Error for BrokerError {}

/// Shape of the Broker's error responses: {"error": "..."}
#[derive(Deserialize)]
struct ErrorBody {
    error: String,
}

/// Talks to the Broker over HTTP. Cheap to clone (the connection pool is shared).
#[derive(Clone)]
pub struct BrokerClient {
    http: reqwest::Client,
    base_url: String,
    /// This app's Broker token, sent as `Authorization: Bearer …`.
    token: Option<Arc<Zeroizing<String>>>,
}

/// An HTTP client for the Broker at `base_url`. For `https://` it trusts only the CA in
/// `BROKER_CA` (a PEM file: `ca.crt` from `settlement-app certgen`) and the Broker's
/// certificate must name the host in the URL; it never falls back to plain HTTP.
pub fn broker_http_client(base_url: &str, timeout: Duration) -> anyhow::Result<reqwest::Client> {
    let https = base_url.starts_with("https://");
    if !https {
        tracing::warn!(
            "BROKER_URL {base_url} is plain HTTP: tokens and account numbers cross the network unencrypted"
        );
    }
    internal_http_client("BROKER_URL", https, timeout)
}

/// A client for calls inside the system. Over HTTPS (`https`) it trusts only the private
/// CA in `BROKER_CA` (the system's internal CA, from `certgen`), checks the server's
/// name, and refuses plain HTTP. `setting` names the URL setting, for error messages.
pub fn internal_http_client(
    setting: &str,
    https: bool,
    timeout: Duration,
) -> anyhow::Result<reqwest::Client> {
    crate::server::install_crypto();
    let mut builder = reqwest::Client::builder().timeout(timeout);
    if https {
        let path = std::env::var("BROKER_CA").map_err(|_| {
            anyhow::anyhow!(
                "{setting} is https, so BROKER_CA must name the internal CA certificate (ca.crt)"
            )
        })?;
        let pem = std::fs::read(&path)
            .map_err(|e| anyhow::anyhow!("can't read BROKER_CA {path}: {e}"))?;
        builder = builder
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(&pem)?)
            .https_only(true);
    }
    Ok(builder.build()?)
}

impl BrokerClient {
    pub fn new(base_url: &str, token: Option<Zeroizing<String>>) -> anyhow::Result<Self> {
        let http = broker_http_client(base_url, Duration::from_secs(3))?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.map(Arc::new),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn status(&self) -> Result<BrokerStatus, BrokerError> {
        self.send(self.http.get(self.url("/status"))).await
    }

    /// The newest audit log entries, optionally only `actor`'s.
    pub async fn audit(
        &self,
        actor: Option<&str>,
        limit: i64,
    ) -> Result<Vec<AuditEntry>, BrokerError> {
        let mut query = vec![("limit", limit.to_string())];
        if let Some(a) = actor {
            query.push(("actor", a.to_string()));
        }
        self.send(self.http.get(self.url("/audit")).query(&query))
            .await
    }

    pub async fn summary(&self) -> Result<Summary, BrokerError> {
        self.send(self.http.get(self.url("/summary"))).await
    }

    /// Newest first: one collection (`/v1/payments`, `/v1/instructions`), or with `None`
    /// every kind (`/v1/transactions`). `None` status means any.
    pub async fn list_instructions(
        &self,
        collection: Option<Collection>,
        status: Option<InstructionStatus>,
        limit: i64,
    ) -> Result<Vec<Instruction>, BrokerError> {
        // The values are fixed lowercase names and a number, so no escaping is needed.
        let collection = collection.map_or("transactions", Collection::path);
        let mut path = format!("/v1/{collection}?limit={limit}");
        if let Some(s) = status {
            path.push_str(&format!("&status={s}"));
        }
        self.send(self.http.get(self.url(&path))).await
    }

    /// One instruction in `collection`: one of another kind is [`BrokerError::NotFound`].
    pub async fn get_instruction(
        &self,
        collection: Collection,
        id: i64,
    ) -> Result<Instruction, BrokerError> {
        self.send(
            self.http
                .get(self.url(&format!("/v1/{}/{id}", collection.path()))),
        )
        .await
    }

    /// Create `new` in `collection` (`POST /v1/payments`, …): in `/v1/instructions` the
    /// Broker works out whether it's a payment or a transfer. `idempotency_key` is the
    /// same for every attempt at one instruction, so a retry or a second submit gets the
    /// first one back rather than a second (see [`crate::instructions::IDEMPOTENCY_HEADER`]).
    pub async fn create_instruction(
        &self,
        collection: Collection,
        new: &NewTransaction,
        idempotency_key: &str,
    ) -> Result<Instruction, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/{}", collection.path())))
                .header(crate::instructions::IDEMPOTENCY_HEADER, idempotency_key)
                .json(new),
        )
        .await
    }

    /// Quote a foreign payment (`POST /v1/fx/quotes`): the rate holds for two minutes.
    pub async fn create_quote(
        &self,
        new: &crate::fx::NewQuote,
    ) -> Result<crate::fx::Quote, BrokerError> {
        self.send(self.http.post(self.url("/v1/fx/quotes")).json(new))
            .await
    }

    /// Cancel a pending instruction in `collection`.
    pub async fn cancel_instruction(
        &self,
        collection: Collection,
        id: i64,
    ) -> Result<Instruction, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/{}/{id}/cancel", collection.path()))),
        )
        .await
    }

    /// Change a pending instruction's amount or payment date, before its window opens.
    pub async fn change_instruction(
        &self,
        collection: Collection,
        id: i64,
        change: &crate::instructions::InstructionChange,
    ) -> Result<Instruction, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/{}/{id}/change", collection.path())))
                .json(change),
        )
        .await
    }

    /// Accounts of every family the `families` list names (all, if it's empty), newest
    /// first. `None` means any status.
    pub async fn list_accounts(
        &self,
        families: &[AccountFamily],
        status: Option<AccountStatus>,
        limit: i64,
    ) -> Result<Vec<Account>, BrokerError> {
        let mut path = format!("/v1/accounts?limit={limit}");
        if let Some(s) = status {
            path.push_str(&format!("&status={s}"));
        }
        if !families.is_empty() {
            let names: Vec<_> = families.iter().map(|f| f.as_str()).collect();
            path.push_str(&format!("&family={}", names.join(",")));
        }
        self.send(self.http.get(self.url(&path))).await
    }

    pub async fn get_account(
        &self,
        family: AccountFamily,
        id: i64,
    ) -> Result<Account, BrokerError> {
        self.send(
            self.http
                .get(self.url(&format!("/v1/{}/{id}", family.path()))),
        )
        .await
    }

    /// Opens one of the Bank's own accounts (ACC-); the Broker issues its number.
    pub async fn create_bank_account(&self, new: &NewBankAccount) -> Result<Account, BrokerError> {
        self.send(self.http.post(self.url("/v1/bank-accounts")).json(new))
            .await
    }

    /// Opens an external account (EXT-). Invalid details, or a bank account or card
    /// that's already open, come back as `BrokerError::Rejected`.
    pub async fn create_external_account(
        &self,
        new: &NewExternalAccount,
    ) -> Result<Account, BrokerError> {
        self.send(self.http.post(self.url("/v1/external-accounts")).json(new))
            .await
    }

    /// Adds a biller (BIL-).
    pub async fn create_billing_account(
        &self,
        new: &NewBillingAccount,
    ) -> Result<Account, BrokerError> {
        self.send(self.http.post(self.url("/v1/billing-accounts")).json(new))
            .await
    }

    pub async fn change_account_status(
        &self,
        family: AccountFamily,
        id: i64,
        status: AccountStatus,
    ) -> Result<Account, BrokerError> {
        let body = AccountStatusChange { status };
        self.send(
            self.http
                .patch(self.url(&format!("/v1/{}/{id}", family.path())))
                .json(&body),
        )
        .await
    }

    /// Reactivate a dormant deposit (its owner, or an admin; the Broker checks).
    /// What closing certificate of deposit `id` now would pay (its owner or an admin).
    pub async fn certificate_quote(
        &self,
        id: i64,
    ) -> Result<crate::certificates::CloseQuote, BrokerError> {
        self.send(
            self.http
                .get(self.url(&format!("/v1/bank-accounts/{id}/certificate"))),
        )
        .await
    }

    /// What happens to certificate of deposit `id` when it matures.
    pub async fn choose_at_maturity(
        &self,
        id: i64,
        choice: &crate::certificates::MaturityChoice,
    ) -> Result<Account, BrokerError> {
        self.send(
            self.http
                .put(self.url(&format!("/v1/bank-accounts/{id}/certificate")))
                .json(choice),
        )
        .await
    }

    /// Close certificate of deposit `id` now, paying it into `pay_to`.
    pub async fn close_certificate(
        &self,
        id: i64,
        close: &crate::certificates::EarlyClose,
    ) -> Result<Account, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/bank-accounts/{id}/certificate/close")))
                .json(close),
        )
        .await
    }

    pub async fn reactivate_account(&self, id: i64) -> Result<Account, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/bank-accounts/{id}/reactivate")))
                .json(&serde_json::json!({})),
        )
        .await
    }

    /// The signed-in person's notices, newest first (at most `limit`), and how many are
    /// unread.
    pub async fn notices(&self, limit: i64) -> Result<crate::notices::Notices, BrokerError> {
        self.send(
            self.http
                .get(self.url("/v1/notices"))
                .query(&[("limit", limit.to_string())]),
        )
        .await
    }

    /// How many of the signed-in person's notices are unread.
    pub async fn unread_notices(&self) -> Result<crate::notices::UnreadCount, BrokerError> {
        self.send(self.http.get(self.url("/v1/notices/unread")))
            .await
    }

    /// Mark the signed-in person's notices up to `up_to` as read; how many are unread
    /// after.
    pub async fn mark_notices_read(
        &self,
        up_to: i64,
    ) -> Result<crate::notices::UnreadCount, BrokerError> {
        self.send(
            self.http
                .post(self.url("/v1/notices/read"))
                .json(&crate::notices::MarkRead { up_to }),
        )
        .await
    }

    /// Give an account to someone else (admins only; the Broker checks).
    pub async fn change_account_owner(
        &self,
        family: AccountFamily,
        id: i64,
        owner: &str,
    ) -> Result<Account, BrokerError> {
        let body = AccountOwnerChange {
            owner: owner.to_string(),
        };
        self.send(
            self.http
                .put(self.url(&format!("/v1/{}/{id}/owner", family.path())))
                .json(&body),
        )
        .await
    }

    /// The deposit products: active ones for a user; for an admin every one (or those
    /// with `status`), with every version and its open deposits.
    pub async fn list_products(
        &self,
        status: Option<crate::products::ProductStatus>,
    ) -> Result<Vec<crate::products::Product>, BrokerError> {
        let query: Vec<(&str, &str)> = status.iter().map(|s| ("status", s.as_str())).collect();
        self.send(
            self.http
                .get(self.url("/v1/deposit-products"))
                .query(&query),
        )
        .await
    }

    /// Add a deposit product with its first terms (admins only; the Broker checks).
    pub async fn create_product(
        &self,
        new: &crate::products::NewProduct,
    ) -> Result<crate::products::Product, BrokerError> {
        self.send(self.http.post(self.url("/v1/deposit-products")).json(new))
            .await
    }

    /// New terms for product `id`: its next version (admins only).
    pub async fn add_product_version(
        &self,
        id: i64,
        terms: crate::products::ProductTerms,
    ) -> Result<crate::products::Product, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/deposit-products/{id}/versions")))
                .json(&crate::products::NewProductVersion { terms }),
        )
        .await
    }

    /// Retire product `id`, or offer it again (admins only).
    pub async fn change_product_status(
        &self,
        id: i64,
        status: crate::products::ProductStatus,
    ) -> Result<crate::products::Product, BrokerError> {
        self.send(
            self.http
                .patch(self.url(&format!("/v1/deposit-products/{id}")))
                .json(&crate::products::ProductStatusChange { status }),
        )
        .await
    }

    /// Move deposit `id` to product version `version_id` (admins only).
    pub async fn move_deposit(&self, id: i64, version_id: i64) -> Result<Account, BrokerError> {
        self.send(
            self.http
                .put(self.url(&format!("/v1/bank-accounts/{id}/product")))
                .json(&crate::products::ProductMove { version_id }),
        )
        .await
    }

    /// The closed days, newest first, at most `limit` (1-366; admins only).
    pub async fn list_deposit_days(
        &self,
        limit: i64,
    ) -> Result<Vec<crate::deposit_days::DepositDay>, BrokerError> {
        self.send(
            self.http
                .get(self.url("/v1/deposit-days"))
                .query(&[("limit", limit)]),
        )
        .await
    }

    /// Close every day that's over and not yet closed, now (admins only).
    pub async fn close_deposit_days(&self) -> Result<crate::deposit_days::DaysClosed, BrokerError> {
        self.send(
            self.http
                .post(self.url("/v1/deposit-days/close"))
                .json(&serde_json::json!({})),
        )
        .await
    }

    /// Deposit `id`'s interest earned and not yet paid (its owner or an admin).
    pub async fn accrued_interest(
        &self,
        id: i64,
    ) -> Result<crate::deposit_days::AccruedInterest, BrokerError> {
        self.send(
            self.http
                .get(self.url(&format!("/v1/bank-accounts/{id}/interest"))),
        )
        .await
    }

    /// The months account `id` has statements for, newest first (its owner or an admin).
    pub async fn statement_months(
        &self,
        id: i64,
    ) -> Result<crate::statements::StatementMonths, BrokerError> {
        self.send(
            self.http
                .get(self.url(&format!("/v1/bank-accounts/{id}/statements"))),
        )
        .await
    }

    /// Account `id`'s statement for `month` ("2026-11": checked by the caller and the
    /// Broker).
    pub async fn monthly_statement(
        &self,
        id: i64,
        month: &str,
    ) -> Result<crate::statements::MonthlyStatement, BrokerError> {
        // Only "YYYY-MM" reaches the URL: anything else would change the path.
        if crate::statements::parse_month(month).is_none() {
            return Err(BrokerError::Rejected(
                "a month is written YYYY-MM, as 2026-11".into(),
            ));
        }
        self.send(
            self.http
                .get(self.url(&format!("/v1/bank-accounts/{id}/statements/{month}"))),
        )
        .await
    }

    /// The trial balance, now or at the end of `as_of` (admins only).
    pub async fn trial_balance(
        &self,
        as_of: Option<chrono::NaiveDate>,
    ) -> Result<crate::gl::TrialBalance, BrokerError> {
        let mut q: Vec<(&str, String)> = Vec::new();
        if let Some(d) = as_of {
            q.push(("as_of", d.to_string()));
        }
        self.send(
            self.http
                .get(self.url("/v1/ledger/trial-balance"))
                .query(&q),
        )
        .await
    }

    /// A GL account's lines, newest first (admins only). Every value goes in the query
    /// string, encoded.
    pub async fn gl_lines(
        &self,
        account: &str,
        from: Option<chrono::NaiveDate>,
        to: Option<chrono::NaiveDate>,
        before: Option<i64>,
        limit: i64,
    ) -> Result<crate::gl::GlLines, BrokerError> {
        let mut q: Vec<(&str, String)> = vec![
            ("account", account.to_string()),
            ("limit", limit.to_string()),
        ];
        if let Some(d) = from {
            q.push(("from", d.to_string()));
        }
        if let Some(d) = to {
            q.push(("to", d.to_string()));
        }
        if let Some(b) = before {
            q.push(("before", b.to_string()));
        }
        self.send(self.http.get(self.url("/v1/ledger/lines")).query(&q))
            .await
    }

    /// The customer deposits or cards (`gl::DEPOSITS` / `gl::CARDS`) with their balances
    /// (admins only).
    pub async fn customer_balances(
        &self,
        kind: &str,
        as_of: Option<chrono::NaiveDate>,
    ) -> Result<crate::gl::CustomerBalances, BrokerError> {
        let mut q: Vec<(&str, String)> = vec![("kind", kind.to_string())];
        if let Some(d) = as_of {
            q.push(("as_of", d.to_string()));
        }
        self.send(self.http.get(self.url("/v1/ledger/customers")).query(&q))
            .await
    }

    /// Cash paid into one of the Bank's deposits (admins only; the Broker checks).
    pub async fn cash_deposit(
        &self,
        id: i64,
        deposit: &crate::ledger::CashDeposit,
    ) -> Result<Account, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/bank-accounts/{id}/deposits")))
                .json(deposit),
        )
        .await
    }

    /// A purchase on one of the Bank's cards (admins only; the Broker checks).
    pub async fn card_charge(
        &self,
        id: i64,
        charge: &crate::ledger::CardCharge,
    ) -> Result<Account, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/bank-accounts/{id}/charges")))
                .json(charge),
        )
        .await
    }

    /// One of the Bank's accounts' statement, newest first.
    pub async fn ledger(
        &self,
        id: i64,
        limit: i64,
    ) -> Result<Vec<crate::ledger::StatementLine>, BrokerError> {
        self.send(
            self.http
                .get(self.url(&format!("/v1/bank-accounts/{id}/ledger?limit={limit}"))),
        )
        .await
    }

    /// Billers, as `which` says: a search by name (up to 20, names that start with it
    /// first), the asker's own private ones, admins' review list or the whole directory.
    /// The Broker decides who may see what.
    pub async fn list_billers(&self, which: BillerList<'_>) -> Result<Vec<Biller>, BrokerError> {
        let query: Vec<(&str, String)> = match which {
            BillerList::Search(q) => vec![("q", q.to_string())],
            BillerList::Mine => vec![("mine", "true".into())],
            BillerList::Review => vec![("review", "true".into())],
            BillerList::All(None) => Vec::new(),
            BillerList::All(Some(s)) => vec![("status", s.to_string())],
        };
        self.send(self.http.get(self.url("/v1/billers")).query(&query))
            .await
    }

    pub async fn get_biller(&self, id: i64) -> Result<Biller, BrokerError> {
        self.send(self.http.get(self.url(&format!("/v1/billers/{id}"))))
            .await
    }

    /// Add a biller to the directory: anyone may (paid by check); only an admin with
    /// bank details.
    pub async fn create_biller(&self, new: &NewBiller) -> Result<Biller, BrokerError> {
        self.send(self.http.post(self.url("/v1/billers")).json(new))
            .await
    }

    /// Correct a biller, give it bank details or retire it (admins only).
    pub async fn change_biller(
        &self,
        id: i64,
        change: &BillerChange,
    ) -> Result<Biller, BrokerError> {
        self.send(
            self.http
                .patch(self.url(&format!("/v1/billers/{id}")))
                .json(change),
        )
        .await
    }

    /// Merge private biller `id` into shared biller `into` (admins only).
    pub async fn merge_biller(&self, id: i64, into: i64) -> Result<Biller, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/billers/{id}/merge")))
                .json(&BillerMerge { into }),
        )
        .await
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// Send a request and decode the JSON reply, turning failures into BrokerError.
    async fn send<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, BrokerError> {
        let unavailable = |e: reqwest::Error| {
            BrokerError::Unavailable(format!(
                "could not reach the Broker at {}: {}",
                self.base_url,
                describe(&e)
            ))
        };
        let request = match &self.token {
            Some(token) => request.header(AUTHORIZATION, format!("Bearer {}", token.as_str())),
            None => request,
        };
        // Who asked, for the Broker's audit log: the person signed in to this web app.
        let request = crate::users::with_acting_user(request);
        // And which request, so the Broker's logs and audit row can be matched to ours.
        let request = crate::request_id::with_request_id(request);
        let resp = request.send().await.map_err(unavailable)?;
        let status = resp.status();
        if status.is_success() {
            return resp.json().await.map_err(unavailable);
        }
        let message = resp
            .json::<ErrorBody>()
            .await
            .map(|b| b.error)
            .unwrap_or_else(|_| status.to_string());
        Err(match status {
            // 403: the token is right but this app may not do that (e.g. record a bank
            // result); the message says why.
            StatusCode::BAD_REQUEST | StatusCode::CONFLICT | StatusCode::FORBIDDEN => {
                BrokerError::Rejected(message)
            }
            StatusCode::NOT_FOUND => BrokerError::NotFound,
            StatusCode::TOO_MANY_REQUESTS => BrokerError::TooManyAttempts(message),
            StatusCode::UNAUTHORIZED => BrokerError::Unavailable(
                "the Broker refused this app's token: it must match the Broker's".into(),
            ),
            _ => BrokerError::Unavailable(format!("the Broker returned {status}: {message}")),
        })
    }
}

/// reqwest's own message is vague ("error sending request"); add the underlying causes
/// (e.g. "Connection refused").
fn describe(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
