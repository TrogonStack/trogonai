//! Progress of the inbound Slack reply process manager on one Board.
//!
//! The record is a projection of the queue streams: the last stream sequence
//! the process manager read, and the threads that still had queued replies at
//! that point. Losing it only makes the next pass rescan from the start.

use anyhow::Result;
use async_nats::jetstream::kv;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize, Serialize)]
pub(super) struct InboundCursor {
    pub(super) position: u64,
    pub(super) threads: Vec<String>,
}

impl InboundCursor {
    /// The cursor and its revision, or an empty cursor when none is stored.
    pub(super) async fn load(bucket: &kv::Store, key: &str) -> Result<(u64, Self)> {
        match bucket.entry(key).await? {
            Some(entry) if entry.operation == kv::Operation::Put => {
                Ok((entry.revision, serde_json::from_slice(&entry.value)?))
            }
            Some(entry) => Ok((entry.revision, Self::default())),
            None => Ok((0, Self::default())),
        }
    }

    /// Stores the cursor unless another pass already moved it.
    pub(super) async fn save(&self, bucket: &kv::Store, key: &str, revision: u64) -> Result<()> {
        match bucket.update(key, serde_json::to_vec(self)?.into(), revision).await {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}
