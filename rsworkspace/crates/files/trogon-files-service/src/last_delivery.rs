//! The last-delivery record (ADR#0108, section 6): the worker writes one when
//! it takes the last delivery of an attempt's opening event, and the
//! sweeper's backstop abandons the attempt as `DELIVERIES_EXHAUSTED` once that
//! delivery's ack wait ran out and the stream still shows it unstarted.
//!
//! JetStream reports no exhausted delivery while no worker pulls, and an
//! exhausted message never moves the consumer's ack floor, so the record is
//! the only durable evidence that no delivery is left.
//!
//! The record carries no time of its own: the backstop dates it by the
//! server's timestamp on the bucket entry, so no worker clock is involved.

use async_nats::jetstream::{consumer, kv};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use trogon_files_domain::domain::{AttemptNumber, FileImportId};

/// Which worker consumer made a delivery, told apart by when it was created:
/// a recreated consumer restarts its sequences at 1, so only its creation
/// time separates its deliveries from the ones of the consumer it replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConsumerIncarnation(DateTime<Utc>);

impl ConsumerIncarnation {
    pub fn of(info: &consumer::Info) -> Self {
        Self(DateTime::<Utc>::from(std::time::SystemTime::from(info.created)))
    }

    pub fn created(&self) -> DateTime<Utc> {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastDelivery {
    /// The worker consumer that made the delivery. A record naming another
    /// consumer than the live one was written for a consumer it replaced.
    pub consumer: ConsumerIncarnation,
    /// The delivery count JetStream reported for the delivery the worker
    /// took. The backstop acts on the record only while it is at least the
    /// worker consumer's live `max_deliver`.
    pub delivered: u64,
    /// The consumer sequence of that delivery. A record whose sequence the
    /// live worker consumer never reached was written for a consumer it
    /// replaced, even when it names the live consumer.
    pub consumer_seq: u64,
}

/// A last-delivery record with the server time its entry was written at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedLastDelivery {
    pub record: LastDelivery,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, thiserror::Error)]
pub enum LastDeliveryError {
    #[error("failed to write the last-delivery record '{key}': {reason}")]
    Write { key: String, reason: String },
    #[error("failed to drop the last-delivery record '{key}': {reason}")]
    Clear { key: String, reason: String },
    #[error("malformed last-delivery record: {0}")]
    Decode(#[from] serde_json::Error),
}

pub fn key(file_import_id: &str, attempt: u32) -> String {
    format!("{file_import_id}.{attempt}")
}

/// Drops the record of a closed attempt. Most attempts never had one, so the
/// key is read first instead of leaving a delete marker for every attempt.
pub async fn clear(bucket: &kv::Store, file_import_id: &str, attempt: u32) -> Result<(), LastDeliveryError> {
    let key = key(file_import_id, attempt);
    let failed = |reason: String| LastDeliveryError::Clear {
        key: key.clone(),
        reason,
    };
    let entry = bucket
        .entry(key.as_str())
        .await
        .map_err(|error| failed(error.to_string()))?;
    if entry.is_some_and(|entry| entry.operation == kv::Operation::Put) {
        bucket
            .delete(key.as_str())
            .await
            .map_err(|error| failed(error.to_string()))?;
    }
    Ok(())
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

impl RecordedLastDelivery {
    /// Reads a bucket entry, dated by the server time it was stored at.
    pub fn from_entry(entry: &kv::Entry) -> Result<Self, LastDeliveryError> {
        Ok(Self {
            record: LastDelivery::decode(&entry.value)?,
            recorded_at: DateTime::<Utc>::from(std::time::SystemTime::from(entry.created)),
        })
    }
}
