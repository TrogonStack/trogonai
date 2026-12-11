//! The last-delivery record (ADR#0108, section 6): the worker writes one when
//! it takes the last delivery of an attempt's opening event, and the
//! sweeper's backstop abandons the attempt as `DELIVERIES_EXHAUSTED` once that
//! delivery's ack wait ran out and the stream still shows it unstarted.
//!
//! JetStream reports no exhausted delivery while no worker pulls, and an
//! exhausted message never moves the consumer's ack floor, so the record is
//! the only durable evidence that no delivery is left.

use async_nats::jetstream::kv;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use trogon_files_domain::domain::{AttemptNumber, FileImportId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastDelivery {
    /// When the worker took the last delivery, by the worker's clock.
    pub delivered_at: DateTime<Utc>,
}

#[derive(Debug, thiserror::Error)]
pub enum LastDeliveryError {
    #[error("failed to write the last-delivery record '{key}': {reason}")]
    Write { key: String, reason: String },
    #[error("malformed last-delivery record: {0}")]
    Decode(#[from] serde_json::Error),
}

pub fn key(file_import_id: &str, attempt: u32) -> String {
    format!("{file_import_id}.{attempt}")
}

impl LastDelivery {
    /// Records the last delivery, replacing a record an older consumer left.
    pub async fn record(
        &self,
        bucket: &kv::Store,
        file_import_id: &FileImportId,
        attempt: AttemptNumber,
    ) -> Result<(), LastDeliveryError> {
        let key = key(file_import_id.as_str(), attempt.get());
        let value = Bytes::from(serde_json::to_vec(self)?);
        bucket
            .put(key.as_str(), value)
            .await
            .map(|_| ())
            .map_err(|error| LastDeliveryError::Write {
                key,
                reason: error.to_string(),
            })
    }

    pub fn decode(value: &[u8]) -> Result<Self, LastDeliveryError> {
        Ok(serde_json::from_slice(value)?)
    }
}
