//! The Broker's API types and a typed client for calling it.
//!
//! The Broker serializes these types and the web apps deserialize the same ones,
//! so the two sides can't drift apart.

use std::{error::Error as _, fmt, time::Duration};

use reqwest::StatusCode;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    accounts::{Account, AccountStatus, AccountStatusChange, NewAccount},
    instructions::{Instruction, InstructionKind, InstructionStatus, NewInstruction, StatusChange},
    routing_directory::{DirectoryLoaded, DirectoryStatus, RoutingEntry},
};

/// Loading the routing directory sends a few megabytes and inserts tens of thousands of
/// rows, so it gets longer than the usual timeout.
const DIRECTORY_LOAD_TIMEOUT: Duration = Duration::from_secs(120);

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

    /// Accounts with `status` (0 if none).
    pub fn account_count(&self, status: AccountStatus) -> i64 {
        self.accounts
            .iter()
            .filter(|c| c.status == status)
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

/// What went wrong calling the Broker.
#[derive(Debug)]
pub enum BrokerError {
    /// The Broker refused the request (400 invalid, 409 conflict). The message is the
    /// Broker's own explanation and is safe to show to users.
    Rejected(String),
    NotFound,
    /// Couldn't reach the Broker, or it (or its database) failed.
    Unavailable(String),
}

impl fmt::Display for BrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(msg) | Self::Unavailable(msg) => f.write_str(msg),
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
}

impl BrokerClient {
    pub fn new(base_url: &str) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn status(&self) -> Result<BrokerStatus, BrokerError> {
        self.send(self.http.get(self.url("/status"))).await
    }

    pub async fn summary(&self) -> Result<Summary, BrokerError> {
        self.send(self.http.get(self.url("/summary"))).await
    }

    /// Newest first. `None` filters mean "any".
    pub async fn list_instructions(
        &self,
        kind: Option<InstructionKind>,
        status: Option<InstructionStatus>,
        limit: i64,
    ) -> Result<Vec<Instruction>, BrokerError> {
        // The values are fixed lowercase names and a number, so no escaping is needed.
        let mut path = format!("/instructions?limit={limit}");
        if let Some(k) = kind {
            path.push_str(&format!("&kind={k}"));
        }
        if let Some(s) = status {
            path.push_str(&format!("&status={s}"));
        }
        self.send(self.http.get(self.url(&path))).await
    }

    pub async fn get_instruction(&self, id: i64) -> Result<Instruction, BrokerError> {
        self.send(self.http.get(self.url(&format!("/instructions/{id}"))))
            .await
    }

    pub async fn create_instruction(
        &self,
        new: &NewInstruction,
    ) -> Result<Instruction, BrokerError> {
        self.send(self.http.post(self.url("/instructions")).json(new))
            .await
    }

    pub async fn change_status(
        &self,
        id: i64,
        status: InstructionStatus,
    ) -> Result<Instruction, BrokerError> {
        let body = StatusChange { status };
        self.send(
            self.http
                .patch(self.url(&format!("/instructions/{id}")))
                .json(&body),
        )
        .await
    }

    /// Newest first. `None` means any status.
    pub async fn list_accounts(
        &self,
        status: Option<AccountStatus>,
        limit: i64,
    ) -> Result<Vec<Account>, BrokerError> {
        let mut path = format!("/accounts?limit={limit}");
        if let Some(s) = status {
            path.push_str(&format!("&status={s}"));
        }
        self.send(self.http.get(self.url(&path))).await
    }

    pub async fn get_account(&self, id: i64) -> Result<Account, BrokerError> {
        self.send(self.http.get(self.url(&format!("/accounts/{id}"))))
            .await
    }

    /// Opens an account. Invalid details, or a bank account or card that's already open,
    /// come back as `BrokerError::Rejected`.
    pub async fn create_account(&self, new: &NewAccount) -> Result<Account, BrokerError> {
        self.send(self.http.post(self.url("/accounts")).json(new))
            .await
    }

    pub async fn change_account_status(
        &self,
        id: i64,
        status: AccountStatus,
    ) -> Result<Account, BrokerError> {
        let body = AccountStatusChange { status };
        self.send(
            self.http
                .patch(self.url(&format!("/accounts/{id}")))
                .json(&body),
        )
        .await
    }

    /// How many routing numbers are loaded, and when.
    pub async fn routing_directory(&self) -> Result<DirectoryStatus, BrokerError> {
        self.send(self.http.get(self.url("/routing-directory")))
            .await
    }

    /// Look up one routing number. `BrokerError::NotFound` if it isn't in the directory;
    /// `Rejected` if it isn't a routing number at all.
    pub async fn lookup_routing_number(
        &self,
        routing_number: &str,
    ) -> Result<RoutingEntry, BrokerError> {
        // Only digits get this far (the Broker checks the rest), so no escaping is needed;
        // anything else is refused here rather than put into a URL.
        if routing_number.is_empty() || !routing_number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(BrokerError::Rejected(
                "routing number must be 9 digits".into(),
            ));
        }
        self.send(
            self.http
                .get(self.url(&format!("/routing-directory/{routing_number}"))),
        )
        .await
    }

    /// Replace the whole routing directory with a FedACH directory file. A file that
    /// isn't valid comes back as `BrokerError::Rejected`, and the old directory stays.
    pub async fn load_routing_directory(
        &self,
        file: Vec<u8>,
    ) -> Result<DirectoryLoaded, BrokerError> {
        self.send(
            self.http
                .put(self.url("/routing-directory"))
                .header(reqwest::header::CONTENT_TYPE, "text/plain")
                .timeout(DIRECTORY_LOAD_TIMEOUT)
                .body(file),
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
            StatusCode::BAD_REQUEST | StatusCode::CONFLICT => BrokerError::Rejected(message),
            StatusCode::NOT_FOUND => BrokerError::NotFound,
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
