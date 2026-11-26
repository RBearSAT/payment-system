//! The Broker's API types and a typed client for calling it.
//!
//! The Broker serializes these types and the web apps deserialize the same ones,
//! so the two sides can't drift apart.

use std::time::Duration;

use anyhow::Context;
use serde::{Deserialize, Serialize};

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

    pub async fn status(&self) -> anyhow::Result<BrokerStatus> {
        let url = format!("{}/status", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("could not reach the Broker at {url}"))?
            .error_for_status()?;
        Ok(resp.json().await?)
    }
}
