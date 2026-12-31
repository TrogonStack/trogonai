//! The projection saved in a key-value bucket, so a restart resumes from a
//! checkpoint.
//!
//! One value holds the read models and the checkpoint they were built at, so
//! the pair is written atomically: a reader sees either the old pair or the new
//! one, never models from one point with a checkpoint from another. The value
//! is gzip-compressed JSON, and it must fit the server's maximum payload (1 MB
//! by default). A projection too large to save is logged and the process falls
//! back to replaying from the first event, as before.
//!
//! Several processes may save, and the last write wins. Every saved value is
//! consistent with its own checkpoint, so an older one only costs a longer
//! catch-up.

use std::io::{Read, Write};

use async_nats::jetstream::kv;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};

use crate::constants::{PROJECTION_FORMAT_VERSION, PROJECTION_KEY};
use crate::projection::{Document, DocumentRef, Projection};

#[derive(Serialize)]
struct Saved<'a> {
    format_version: u32,
    checkpoint: u64,
    projection: DocumentRef<'a>,
}

#[derive(Deserialize)]
struct Loaded {
    format_version: u32,
    checkpoint: u64,
    projection: Document,
}

pub(crate) struct SnapshotStore {
    kv: kv::Store,
    /// Events a catch-up applies before the projection is saved again.
    pub every: usize,
}

impl SnapshotStore {
    pub(crate) fn new(kv: kv::Store, every: usize) -> Self {
        Self { kv, every }
    }

    /// The saved projection and its checkpoint, or none when there is nothing
    /// usable: no value, another format, or a value that cannot be read.
    pub(crate) async fn load(&self) -> Option<(u64, Projection)> {
        let bytes = match self.kv.get(PROJECTION_KEY).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(%error, "could not read the saved projection; rebuilding from the first event");
                return None;
            }
        };
        match decode(&bytes) {
            Ok(loaded) if loaded.format_version == PROJECTION_FORMAT_VERSION => {
                Some((loaded.checkpoint, loaded.projection.into()))
            }
            Ok(loaded) => {
                tracing::warn!(
                    found = loaded.format_version,
                    expected = PROJECTION_FORMAT_VERSION,
                    "the saved projection has another format; rebuilding from the first event"
                );
                None
            }
            Err(error) => {
                tracing::warn!(%error, "the saved projection is unreadable; rebuilding from the first event");
                None
            }
        }
    }

    /// The value to save for `projection` as built at `checkpoint`, or none
    /// when it cannot be encoded.
    pub(crate) fn encode(&self, checkpoint: u64, projection: &Projection) -> Option<Vec<u8>> {
        match encode(checkpoint, projection) {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                tracing::warn!(%error, "could not encode the projection for saving");
                None
            }
        }
    }

    /// Saves an encoded projection. A failure is logged: the projection stays
    /// correct in memory, and only the next restart is slower.
    pub(crate) async fn put(&self, bytes: Option<Vec<u8>>) {
        let Some(bytes) = bytes else { return };
        if let Err(error) = self.kv.put(PROJECTION_KEY, bytes.into()).await {
            tracing::warn!(%error, "could not save the projection; a restart will replay more events");
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum CodecError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

fn encode(checkpoint: u64, projection: &Projection) -> Result<Vec<u8>, CodecError> {
    let saved = Saved {
        format_version: PROJECTION_FORMAT_VERSION,
        checkpoint,
        projection: projection.document(),
    };
    let json = serde_json::to_vec(&saved)?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&json)?;
    Ok(encoder.finish()?)
}

fn decode(bytes: &[u8]) -> Result<Loaded, CodecError> {
    let mut json = Vec::new();
    GzDecoder::new(bytes).read_to_end(&mut json)?;
    Ok(serde_json::from_slice(&json)?)
}

#[cfg(test)]
mod tests {
    use trogon_agent_vault_domain::vault::VaultState;
    use trogonai_proto::agent_vault::state_v1alpha1 as state;

    #[test]
    fn projection_json_cannot_bypass_snapshot_validation() {
        let partial = state::AgentVaultState {
            open: Some(true),
            ..Default::default()
        };
        let json = serde_json::to_vec(&partial).unwrap();
        assert!(serde_json::from_slice::<VaultState>(&json).is_err());
        let valid = VaultState::default();
        let json = serde_json::to_vec(&valid).unwrap();
        assert_eq!(serde_json::from_slice::<VaultState>(&json).unwrap(), valid);
    }
}
