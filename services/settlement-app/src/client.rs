//! Calls to the Broker with the settlement token: its settlement endpoints, and the
//! instruction calls only this app may make (recording the bank's result).

use std::time::Duration;

use common::{
    broker::BrokerError,
    instructions::{Instruction, InstructionStatus, Rail, StatusChange},
    settlement::{
        AUTH_SCHEME, Batch, BatchReleased, BatchWritten, Claim, ClaimRequest, Overview, ResealList,
        Resealed, Rotated, RotationDone, RotationList,
    },
};
use reqwest::{RequestBuilder, StatusCode, header::AUTHORIZATION};
use serde::{Deserialize, de::DeserializeOwned};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct SettlementClient {
    http: reqwest::Client,
    base_url: String,
    token: std::sync::Arc<Zeroizing<String>>,
    /// This app's outbox id: named on every claim, and on finishing one.
    outbox: String,
}

#[derive(Deserialize)]
struct ErrorBody {
    error: String,
}

impl SettlementClient {
    pub fn new(base_url: &str, token: Zeroizing<String>, outbox: String) -> anyhow::Result<Self> {
        Ok(Self {
            // Claims can carry up to 500 instructions: allow more time than page calls.
            http: common::broker::broker_http_client(base_url, Duration::from_secs(15))?,
            base_url: base_url.trim_end_matches('/').to_string(),
            token: std::sync::Arc::new(token),
            outbox,
        })
    }

    /// This app's outbox id.
    pub fn outbox(&self) -> &str {
        &self.outbox
    }

    pub async fn overview(&self) -> Result<Overview, BrokerError> {
        self.send(self.http.get(self.url("/settlement"))).await
    }

    pub async fn claim(&self, rail: Rail) -> Result<Claim, BrokerError> {
        let body = ClaimRequest {
            rail,
            limit: None,
            outbox: Some(self.outbox.clone()),
        };
        self.send(self.http.post(self.url("/settlement/batches")).json(&body))
            .await
    }

    pub async fn written(
        &self,
        id: i64,
        file_name: &str,
        sha256: &str,
        correspondent_file_id: Option<&str>,
    ) -> Result<Batch, BrokerError> {
        let body = BatchWritten {
            file_name: file_name.into(),
            file_sha256: sha256.into(),
            correspondent_file_id: correspondent_file_id.map(str::to_string),
            outbox: Some(self.outbox.clone()),
        };
        self.send(
            self.http
                .post(self.url(&format!("/settlement/batches/{id}/written")))
                .json(&body),
        )
        .await
    }

    pub async fn release(&self, id: i64, error: &str) -> Result<Batch, BrokerError> {
        let body = BatchReleased {
            error: error.into(),
            outbox: Some(self.outbox.clone()),
        };
        self.send(
            self.http
                .post(self.url(&format!("/settlement/batches/{id}/release")))
                .json(&body),
        )
        .await
    }

    /// Accounts whose numbers are still sealed under an old reference.
    pub async fn reseal_list(&self) -> Result<ResealList, BrokerError> {
        self.send(self.http.get(self.url("/settlement/reseal")))
            .await
    }

    /// Swap in the new seals for all of them, in one transaction.
    pub async fn reseal(&self, list: &ResealList) -> Result<Resealed, BrokerError> {
        self.send(self.http.post(self.url("/settlement/reseal")).json(list))
            .await
    }

    /// What still uses a retired key (see rotate.rs).
    pub async fn rotation_list(&self) -> Result<RotationList, BrokerError> {
        self.send(self.http.get(self.url("/settlement/rotation")))
            .await
    }

    /// Swap in the new seals and fingerprints, all in one transaction.
    pub async fn rotate(&self, done: &RotationDone) -> Result<Rotated, BrokerError> {
        self.send(self.http.post(self.url("/settlement/rotation")).json(done))
            .await
    }

    /// Instructions waiting for the bank's answer (newest first, up to 200).
    /// What the ledger moved through the nostro accounts since `since`.
    pub async fn nostro(
        &self,
        since: chrono::DateTime<chrono::Utc>,
    ) -> Result<common::settlement::NostroLedger, BrokerError> {
        let since = since.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        self.send(
            self.http
                .get(self.url("/settlement/nostro"))
                .query(&[("since", since)]),
        )
        .await
    }

    /// One batch and its entries (numbers masked).
    /// An admin finishes another outbox's batch by hand (see `finish.rs`).
    pub async fn finish(
        &self,
        id: i64,
        body: &common::settlement::BatchFinish,
    ) -> Result<Batch, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/settlement/batches/{id}/finish")))
                .json(body),
        )
        .await
    }

    pub async fn batch(&self, id: i64) -> Result<common::settlement::BatchDetail, BrokerError> {
        self.send(
            self.http
                .get(self.url(&format!("/settlement/batches/{id}"))),
        )
        .await
    }

    pub async fn submitted(&self) -> Result<Vec<Instruction>, BrokerError> {
        self.send(
            self.http
                .get(self.url("/v1/transactions?status=submitted&limit=200")),
        )
        .await
    }

    /// Record the bank's answer: `completed` or `failed`. Only this app may.
    pub async fn record_result(
        &self,
        id: i64,
        status: InstructionStatus,
        reason: Option<&str>,
        conversion: Option<common::correspondent::Conversion>,
    ) -> Result<Instruction, BrokerError> {
        self.send(
            self.http
                .post(self.url(&format!("/v1/transactions/{id}/result")))
                .json(&StatusChange {
                    status,
                    reason: reason.map(str::to_string),
                    conversion,
                }),
        )
        .await
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    async fn send<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T, BrokerError> {
        let request = request.header(
            AUTHORIZATION,
            format!("{AUTH_SCHEME} {}", self.token.as_str()),
        );
        // Who asked, for the Broker's audit log.
        let request = common::users::with_acting_user(request);
        // And which request (or background round), to match the Broker's logs to ours.
        let request = common::request_id::with_request_id(request);
        let unavailable = |e: reqwest::Error| {
            BrokerError::Unavailable(format!("settlement call to the Broker failed: {e}"))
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
            StatusCode::BAD_REQUEST | StatusCode::CONFLICT | StatusCode::FORBIDDEN => {
                BrokerError::Rejected(message)
            }
            StatusCode::NOT_FOUND => BrokerError::NotFound,
            StatusCode::UNAUTHORIZED => BrokerError::Unavailable(
                "the Broker refused the settlement token: SETTLEMENT_TOKEN must match on both"
                    .into(),
            ),
            _ => BrokerError::Unavailable(format!("the Broker returned {status}: {message}")),
        })
    }
}
