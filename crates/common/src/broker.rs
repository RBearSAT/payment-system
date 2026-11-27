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
        Account, AccountFamily, AccountStatus, AccountStatusChange, NewBankAccount,
        NewBillingAccount, NewExternalAccount,
    },
    instructions::{
        Instruction, InstructionKind, InstructionStatus, NewInstruction, NewTransaction,
    },
    users::{NewUser, PasswordChange, PasswordReset, SignInRequest, SignedIn, User, UserChange},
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
    /// "web apps" or "settlement".
    pub via: String,
    /// e.g. "instruction.create".
    pub action: String,
    /// e.g. "instruction 12".
    pub target: String,
    pub detail: String,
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
    /// `APP_TOKEN`, sent as `Authorization: Bearer …`. Without it only `/status` answers.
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

    /// Newest first: one kind's own collection (`/v1/payments`), or with `None` every
    /// kind (`/v1/transactions`). `None` status means any.
    pub async fn list_instructions(
        &self,
        kind: Option<InstructionKind>,
        status: Option<InstructionStatus>,
        limit: i64,
    ) -> Result<Vec<Instruction>, BrokerError> {
        // The values are fixed lowercase names and a number, so no escaping is needed.
        let collection = kind.map_or("transactions", InstructionKind::plural);
        let mut path = format!("/v1/{collection}?limit={limit}");
        if let Some(s) = status {
            path.push_str(&format!("&status={s}"));
        }
        self.send(self.http.get(self.url(&path))).await
    }

    /// One instruction of `kind`: one of another kind is [`BrokerError::NotFound`].
    pub async fn get_instruction(
        &self,
        kind: InstructionKind,
        id: i64,
    ) -> Result<Instruction, BrokerError> {
        self.send(
            self.http
                .get(self.url(&format!("/v1/{}/{id}", kind.plural()))),
        )
        .await
    }

    /// Send `new` to its kind's path (`POST /v1/payments`, …).
    pub async fn create_instruction(
        &self,
        new: &NewInstruction,
    ) -> Result<Instruction, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/{}", new.kind.plural())))
                .json(&NewTransaction::from(new)),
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

    /// Cancel a pending instruction of `kind`.
    pub async fn cancel_instruction(
        &self,
        kind: InstructionKind,
        id: i64,
    ) -> Result<Instruction, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/{}/{id}/cancel", kind.plural()))),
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

    /// Check a name and password: who they are if right, `None` if not. `client` is the
    /// browser's address, for the Broker's limits on attempts.
    pub async fn sign_in(
        &self,
        name: &str,
        password: &str,
        client: Option<std::net::IpAddr>,
    ) -> Result<Option<SignedIn>, BrokerError> {
        let body = SignInRequest {
            name: name.into(),
            password: password.into(),
            client: client.map(|ip| ip.to_string()),
        };
        self.send(self.http.post(self.url("/auth/sign-in")).json(&body))
            .await
    }

    /// The signed-in person changes their own password.
    pub async fn change_password(&self, change: &PasswordChange) -> Result<(), BrokerError> {
        self.send::<serde::de::IgnoredAny>(self.http.post(self.url("/auth/password")).json(change))
            .await
            .map(|_| ())
    }

    /// Everyone who may sign in (admins only: the Users app's token).
    pub async fn list_users(&self) -> Result<Vec<User>, BrokerError> {
        self.send(self.http.get(self.url("/users"))).await
    }

    pub async fn create_user(&self, new: &NewUser) -> Result<User, BrokerError> {
        self.send(self.http.post(self.url("/users")).json(new))
            .await
    }

    pub async fn change_user(&self, id: i64, change: &UserChange) -> Result<User, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/users/{id}")))
                .json(change),
        )
        .await
    }

    pub async fn reset_password(
        &self,
        id: i64,
        reset: &PasswordReset,
    ) -> Result<User, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/users/{id}/password")))
                .json(reset),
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
