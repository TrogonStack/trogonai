//! Binary checkpoint envelope for libtrogonai session kernel restore.

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use trogonai_harness_session::{durable_turn_json, parse_durable_turn};
use trogonai_harness_types::ProviderUsage;
use trogonai_harness_types::history::HistoryTurn;

pub use crate::constants::{HEADER_BYTES, MAGIC, MAX_CHECKPOINT_BYTES, MAX_HISTORY_TURNS, VERSION};

/// Why a checkpoint could not be written or read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CheckpointError {
    /// The encoded blob would exceed the size limit.
    #[error("checkpoint too large")]
    CheckpointTooLarge,
    /// Header, length, or digest did not match.
    #[error("corrupt checkpoint")]
    CorruptCheckpoint,
    /// Payload JSON did not describe a checkpoint.
    #[error("invalid checkpoint")]
    InvalidCheckpoint,
    /// The header version is not one this runtime reads.
    #[error("unsupported checkpoint version")]
    UnsupportedCheckpointVersion,
}

/// The JSON payload written inside a checkpoint envelope.
#[derive(Serialize)]
struct CheckpointPayload {
    history: Vec<Value>,
    usage: ProviderUsage,
}

/// A decoded kernel checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedCheckpoint {
    /// Turns the checkpoint captured.
    pub history: Vec<HistoryTurn>,
    /// Token usage recorded beside the history.
    pub usage: ProviderUsage,
}

/// Writes history and usage into a checksummed kernel checkpoint blob.
///
/// # Errors
///
/// [`CheckpointError::CheckpointTooLarge`] when the history exceeds
/// [`MAX_HISTORY_TURNS`] or the payload would not fit under [`MAX_CHECKPOINT_BYTES`].
pub fn encode(history: &[HistoryTurn], usage: ProviderUsage) -> Result<Vec<u8>, CheckpointError> {
    if history.len() > MAX_HISTORY_TURNS {
        return Err(CheckpointError::CheckpointTooLarge);
    }

    let history_values: Vec<Value> = history.iter().map(durable_turn_json).collect();
    let payload_value = CheckpointPayload {
        history: history_values,
        usage,
    };
    let payload = serde_json::to_vec(&payload_value).map_err(|_| CheckpointError::InvalidCheckpoint)?;
    if payload.len() > MAX_CHECKPOINT_BYTES.saturating_sub(HEADER_BYTES) {
        return Err(CheckpointError::CheckpointTooLarge);
    }

    let mut out = vec![0_u8; HEADER_BYTES + payload.len()];
    out[..MAGIC.len()].copy_from_slice(MAGIC);
    out[4..6].copy_from_slice(&VERSION.to_le_bytes());
    out[6..8].copy_from_slice(&0_u16.to_le_bytes());
    out[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    let digest = Sha256::digest(&payload);
    out[12..HEADER_BYTES].copy_from_slice(&digest);
    out[HEADER_BYTES..].copy_from_slice(&payload);
    Ok(out)
}

/// Reads a kernel checkpoint blob written by [`encode`].
///
/// # Errors
///
/// [`CheckpointError`] when the blob is truncated, tampered with, or not a
/// checkpoint this runtime understands.
pub fn decode(bytes: &[u8]) -> Result<DecodedCheckpoint, CheckpointError> {
    if bytes.len() > MAX_CHECKPOINT_BYTES {
        return Err(CheckpointError::CorruptCheckpoint);
    }
    let Some((header, payload)) = bytes.split_first_chunk::<HEADER_BYTES>() else {
        return Err(CheckpointError::CorruptCheckpoint);
    };
    let [m0, m1, m2, m3, v0, v1, r0, r1, l0, l1, l2, l3, ref stored_digest @ ..] = *header;
    if [m0, m1, m2, m3] != *MAGIC {
        return Err(CheckpointError::CorruptCheckpoint);
    }
    if u16::from_le_bytes([v0, v1]) != VERSION {
        return Err(CheckpointError::UnsupportedCheckpointVersion);
    }
    if u16::from_le_bytes([r0, r1]) != 0 {
        return Err(CheckpointError::CorruptCheckpoint);
    }
    let payload_len = u32::from_le_bytes([l0, l1, l2, l3]) as usize;
    if payload_len != payload.len() {
        return Err(CheckpointError::CorruptCheckpoint);
    }
    let digest = Sha256::digest(payload);
    if digest.as_slice() != stored_digest {
        return Err(CheckpointError::CorruptCheckpoint);
    }

    let parsed: Value = serde_json::from_slice(payload).map_err(|_| CheckpointError::InvalidCheckpoint)?;
    let object = parsed.as_object().ok_or(CheckpointError::InvalidCheckpoint)?;
    let history_value = object.get("history").ok_or(CheckpointError::InvalidCheckpoint)?;
    let usage_value = object.get("usage").ok_or(CheckpointError::InvalidCheckpoint)?;
    let entries = history_value.as_array().ok_or(CheckpointError::InvalidCheckpoint)?;
    if entries.len() > MAX_HISTORY_TURNS {
        return Err(CheckpointError::InvalidCheckpoint);
    }
    let history = entries
        .iter()
        .map(parse_durable_turn)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| CheckpointError::InvalidCheckpoint)?;
    let usage: ProviderUsage =
        serde_json::from_value(usage_value.clone()).map_err(|_| CheckpointError::InvalidCheckpoint)?;
    Ok(DecodedCheckpoint { history, usage })
}

#[cfg(test)]
mod tests;
