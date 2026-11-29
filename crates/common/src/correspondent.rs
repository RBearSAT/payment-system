//! The correspondent bank: who pays foreign payments for the Bank, from the Bank's own
//! accounts there (its nostro accounts, one per currency), and who sets exchange rates.
//!
//! For this test system it's `correspondent-mock`; `CORRESPONDENT_URL` points at it, so
//! a real one could take its place behind the same API. Every call carries
//! `Authorization: Bearer $CORRESPONDENT_TOKEN`; only the Broker (rates) and the
//! Settlement app (files and results) hold it.
//!
//! | Method | Path                    | What                                              |
//! |--------|-------------------------|---------------------------------------------------|
//! | GET    | `/rates?base=USD`       | Mid-market rates ([`crate::fx::RateSheet`])       |
//! | POST   | `/files`                | Upload a Bacs, SEPA or wire file ([`FileUpload`]); 201 [`FileAccepted`], or 400 if it's malformed |
//! | GET    | `/files?name=…`         | The file it took under that name ([`FileAccepted`]), or 404 if it never got one |
//! | GET    | `/files?prefix=…`       | Every file whose name starts so ([`FoundFiles`]; a batch's names start `{rail}-{batch:06}-`) |
//! | GET    | `/files/{id}/results`   | How each payment in it went ([`FileResults`])     |
//! | GET    | `/nostro`               | The Bank's balances there ([`NostroStatement`])   |

use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{broker::internal_http_client, fx::RateSheet, instructions::Rail};

/// Body of `POST /files`. The file holds full account numbers, so it only ever travels
/// over TLS, and the correspondent doesn't send it back.
#[derive(Serialize, Deserialize)]
pub struct FileUpload {
    pub rail: Rail,
    pub file_name: String,
    #[serde(with = "zeroizing_text")]
    pub contents: Zeroizing<String>,
}

/// Serde for a [`Zeroizing`] string, so the file is wiped wherever it's dropped.
mod zeroizing_text {
    use serde::{Deserialize, Deserializer, Serializer};
    use zeroize::Zeroizing;

    pub fn serialize<S: Serializer>(text: &Zeroizing<String>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(text)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
        String::deserialize(d).map(Zeroizing::new)
    }
}

impl std::fmt::Debug for FileUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileUpload")
            .field("rail", &self.rail)
            .field("file_name", &self.file_name)
            .field("contents", &"[redacted]")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileAccepted {
    /// The correspondent's id for it, to ask for its results.
    pub file_id: String,
    pub payments: usize,
}

/// `GET /files?prefix=…`: the files it took whose names start so.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FoundFiles {
    pub files: Vec<FoundFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FoundFile {
    pub file_name: String,
    pub file_id: String,
}

/// How a batch's file names start, whenever they were written: so the correspondent can
/// be asked about a batch whose file isn't in this outbox.
pub fn batch_prefix(rail: Rail, batch_id: i64) -> String {
    format!("{rail}-{batch_id:06}-")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    /// Still being paid: ask again later.
    Processing,
    /// Every payment has its result.
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileResults {
    pub file_id: String,
    pub status: FileStatus,
    /// Empty while processing.
    pub payments: Vec<PaymentResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaymentResult {
    /// Our instruction, from the file's own reference (`PI-12`, `PI12 …`).
    pub instruction_id: i64,
    pub completed: bool,
    /// Why it failed, in words ("account closed").
    #[serde(default)]
    pub reason: Option<String>,
    /// A completed payment: what the currency it paid out cost the Bank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversion: Option<Conversion>,
}

/// What the correspondent charged the Bank for a payment's currency: at `rate` (units of
/// the payment's currency per US dollar, as it dealt when it paid), `usd_minor` cents.
/// The Bank books a payment abroad at this, not at its own quote: the difference is its
/// exchange gain or loss.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conversion {
    pub rate: String,
    pub usd_minor: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NostroStatement {
    pub accounts: Vec<NostroAccount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NostroAccount {
    pub currency: String,
    /// When the statement starts (the balance was `opening_minor` then).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_at: Option<chrono::DateTime<chrono::Utc>>,
    pub opening_minor: i64,
    pub balance_minor: i64,
    /// Newest first.
    pub entries: Vec<NostroEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NostroEntry {
    pub at: chrono::DateTime<chrono::Utc>,
    pub instruction_id: i64,
    /// In the account's currency: negative, money out.
    pub amount_minor: i64,
    pub file_id: String,
    /// What that currency cost the Bank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversion: Option<Conversion>,
}

#[derive(Debug)]
pub enum CorrespondentError {
    /// It answered, and refused (the reason is its own words).
    Refused(String),
    /// It couldn't be reached, or answered nonsense.
    Unavailable(String),
}

impl std::fmt::Display for CorrespondentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(m) => write!(f, "the correspondent refused: {m}"),
            Self::Unavailable(m) => write!(f, "the correspondent is unavailable: {m}"),
        }
    }
}

impl std::error::Error for CorrespondentError {}

/// A client for the correspondent at `CORRESPONDENT_URL`, with `CORRESPONDENT_TOKEN`.
/// Over HTTPS it trusts only the internal CA (`BROKER_CA`), like every other hop.
#[derive(Clone)]
pub struct CorrespondentClient {
    http: reqwest::Client,
    base_url: String,
    token: std::sync::Arc<Zeroizing<String>>,
}

/// Whether a correspondent is set up: `CORRESPONDENT_TOKEN` is set and not blank (Compose
/// passes an unset variable as an empty one).
pub fn configured() -> bool {
    std::env::var("CORRESPONDENT_TOKEN").is_ok_and(|t| !t.trim().is_empty())
}

impl CorrespondentClient {
    pub fn new(base_url: &str, token: Zeroizing<String>) -> anyhow::Result<Self> {
        let https = base_url.starts_with("https://");
        if !https {
            tracing::warn!(
                "CORRESPONDENT_URL {base_url} is plain HTTP: files cross the network unencrypted"
            );
        }
        Ok(Self {
            http: internal_http_client("CORRESPONDENT_URL", https, Duration::from_secs(10))?,
            base_url: base_url.trim_end_matches('/').to_string(),
            token: std::sync::Arc::new(token),
        })
    }

    /// From `CORRESPONDENT_URL` (default `http://correspondent-mock:3000`) and
    /// `CORRESPONDENT_TOKEN` (required).
    pub fn from_env() -> anyhow::Result<Self> {
        let url = std::env::var("CORRESPONDENT_URL")
            .unwrap_or_else(|_| "http://correspondent-mock:3000".into());
        let token = std::env::var("CORRESPONDENT_TOKEN")
            .map_err(|_| anyhow::anyhow!("CORRESPONDENT_TOKEN must be set"))?;
        if token.len() < 32 {
            anyhow::bail!("CORRESPONDENT_TOKEN must be at least 32 characters");
        }
        Self::new(&url, Zeroizing::new(token))
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn rates(&self, base: &str) -> Result<RateSheet, CorrespondentError> {
        self.send(
            self.http
                .get(format!("{}/rates?base={base}", self.base_url)),
        )
        .await
    }

    pub async fn upload(&self, file: &FileUpload) -> Result<FileAccepted, CorrespondentError> {
        self.send(
            self.http
                .post(format!("{}/files", self.base_url))
                .json(file),
        )
        .await
    }

    /// Whether it has a file sent under `file_name`: `Ok(None)` when it says it never got
    /// one. Asked when an upload got no answer, before the batch is released, since the
    /// upload may have arrived even so.
    pub async fn find(&self, file_name: &str) -> Result<Option<FileAccepted>, CorrespondentError> {
        let response = self
            .http
            .get(format!("{}/files", self.base_url))
            .query(&[("name", file_name)])
            .bearer_auth(self.token.as_str());
        let response = crate::request_id::with_request_id(response)
            .send()
            .await
            .map_err(|e| CorrespondentError::Unavailable(e.without_url().to_string()))?;
        match response.status() {
            reqwest::StatusCode::NOT_FOUND => Ok(None),
            s if s.is_success() => response
                .json()
                .await
                .map(Some)
                .map_err(|e| CorrespondentError::Unavailable(format!("unexpected answer: {e}"))),
            s => Err(CorrespondentError::Unavailable(format!("HTTP {s}"))),
        }
    }

    /// The files it took whose names start with `prefix` (see [`batch_prefix`]).
    pub async fn find_prefix(&self, prefix: &str) -> Result<FoundFiles, CorrespondentError> {
        self.send(
            self.http
                .get(format!("{}/files", self.base_url))
                .query(&[("prefix", prefix)]),
        )
        .await
    }

    pub async fn results(&self, file_id: &str) -> Result<FileResults, CorrespondentError> {
        let id: String = file_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        self.send(
            self.http
                .get(format!("{}/files/{id}/results", self.base_url)),
        )
        .await
    }

    pub async fn nostro(&self) -> Result<NostroStatement, CorrespondentError> {
        self.send(self.http.get(format!("{}/nostro", self.base_url)))
            .await
    }

    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, CorrespondentError> {
        let response = crate::request_id::with_request_id(request.bearer_auth(self.token.as_str()))
            .send()
            .await
            .map_err(|e| CorrespondentError::Unavailable(e.without_url().to_string()))?;
        let status = response.status();
        if status.is_success() {
            return response
                .json()
                .await
                .map_err(|e| CorrespondentError::Unavailable(format!("unexpected answer: {e}")));
        }
        let text = response.text().await.unwrap_or_default();
        let message = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
            .unwrap_or_else(|| format!("HTTP {status}"));
        if status.is_client_error() {
            Err(CorrespondentError::Refused(message))
        } else {
            Err(CorrespondentError::Unavailable(message))
        }
    }
}
