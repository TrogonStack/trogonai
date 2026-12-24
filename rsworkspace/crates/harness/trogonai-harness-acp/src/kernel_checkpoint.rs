//! Libtrogonai kernel checkpoint encoding for an in-memory agent.

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;
use trogonai_harness_agent::kernel_checkpoint::MAGIC;
use trogonai_harness_session::durable_turn::{durable_turn_json, parse_durable_turn};
use trogonai_harness_text::base64;
use trogonai_harness_types::ProviderUsage;
use trogonai_harness_types::history::HistoryTurn;

use crate::checkpoint_context::CheckpointContext;

mod constants;
pub(crate) use constants::HEADER_BYTES;
pub use constants::MAX_CHECKPOINT_BYTES;
use constants::{MAX_HISTORY_TURNS, VERSION};

/// Why a kernel checkpoint could not be written or read.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum KernelCheckpointError {
    /// The payload would exceed the size limit.
    #[error("checkpoint too large")]
    TooLarge,
    /// The bytes are not a well-formed checkpoint envelope.
    #[error("corrupt checkpoint")]
    Corrupt,
    /// The payload JSON is not a valid checkpoint body.
    #[error("invalid checkpoint")]
    Invalid,
    /// The header names an unsupported version.
    #[error("unsupported checkpoint version")]
    UnsupportedVersion,
    /// Restore was attempted on an agent that is no longer fresh.
    #[error("agent not fresh")]
    NotFresh,
}

/// The checkpoint body, in the key order the kernel writes it.
#[derive(Serialize)]
struct PayloadWire {
    history: Vec<Value>,
    usage: ProviderUsage,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<Value>,
}

/// Encodes `history` and `usage` the way the libtrogonai kernel expects.
///
/// # Errors
///
/// Returns [`KernelCheckpointError::TooLarge`] when the encoded body would not
/// fit under [`MAX_CHECKPOINT_BYTES`].
pub fn encode(history: &[HistoryTurn], usage: ProviderUsage) -> Result<Vec<u8>, KernelCheckpointError> {
    encode_with_context(history, usage, None)
}

/// Encodes optional informational context beside history and usage.
///
/// # Errors
/// Returns an error when the checkpoint exceeds its bounds.
pub fn encode_with_context(
    history: &[HistoryTurn],
    usage: ProviderUsage,
    context: Option<&CheckpointContext>,
) -> Result<Vec<u8>, KernelCheckpointError> {
    if history.len() > MAX_HISTORY_TURNS {
        return Err(KernelCheckpointError::TooLarge);
    }
    let history_json: Vec<Value> = history.iter().map(durable_turn_json).collect();
    let payload = PayloadWire {
        history: history_json,
        usage,
        context: context.map(CheckpointContext::to_json),
    };
    let payload_bytes = serde_json::to_vec(&payload).map_err(|_| KernelCheckpointError::Invalid)?;
    if payload_bytes.len() > MAX_CHECKPOINT_BYTES - HEADER_BYTES {
        return Err(KernelCheckpointError::TooLarge);
    }
    let mut out = vec![0_u8; HEADER_BYTES + payload_bytes.len()];
    out[..MAGIC.len()].copy_from_slice(MAGIC);
    out[4..6].copy_from_slice(&VERSION.to_le_bytes());
    out[6..8].copy_from_slice(&0_u16.to_le_bytes());
    out[8..12].copy_from_slice(&(payload_bytes.len() as u32).to_le_bytes());
    out[12..HEADER_BYTES].copy_from_slice(&Sha256::digest(&payload_bytes));
    out[HEADER_BYTES..].copy_from_slice(&payload_bytes);
    Ok(out)
}

/// Decodes a kernel checkpoint envelope.
///
/// # Errors
///
/// Returns one of the [`KernelCheckpointError`] variants when the envelope or
/// payload is not valid.
pub fn decode(bytes: &[u8]) -> Result<(Vec<HistoryTurn>, ProviderUsage), KernelCheckpointError> {
    let decoded = decode_with_context(bytes)?;
    Ok((decoded.history, decoded.usage))
}

/// A validated kernel checkpoint and its optional diagnostic context.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedCheckpoint {
    /// Restorable conversation history.
    pub history: Vec<HistoryTurn>,
    /// Usage recorded beside the history.
    pub usage: ProviderUsage,
    /// Informational metadata, never restored into session settings.
    pub context: Option<CheckpointContext>,
}

/// Decodes history, usage and optional informational context.
///
/// # Errors
/// Returns an error for invalid envelopes, payloads or context.
pub fn decode_with_context(bytes: &[u8]) -> Result<DecodedCheckpoint, KernelCheckpointError> {
    if bytes.len() < HEADER_BYTES || bytes.len() > MAX_CHECKPOINT_BYTES {
        return Err(KernelCheckpointError::Corrupt);
    }
    if !bytes.starts_with(MAGIC) {
        return Err(KernelCheckpointError::Corrupt);
    }
    let Some(
        &[
            _,
            _,
            _,
            _,
            version_low,
            version_high,
            flags_low,
            flags_high,
            len0,
            len1,
            len2,
            len3,
        ],
    ) = bytes.first_chunk::<12>()
    else {
        return Err(KernelCheckpointError::Corrupt);
    };
    if u16::from_le_bytes([version_low, version_high]) != VERSION {
        return Err(KernelCheckpointError::UnsupportedVersion);
    }
    if u16::from_le_bytes([flags_low, flags_high]) != 0 {
        return Err(KernelCheckpointError::Corrupt);
    }
    let payload_len = u32::from_le_bytes([len0, len1, len2, len3]) as usize;
    if payload_len != bytes.len() - HEADER_BYTES {
        return Err(KernelCheckpointError::Corrupt);
    }
    let payload = &bytes[HEADER_BYTES..];
    let digest = Sha256::digest(payload);
    if digest.as_slice() != &bytes[12..HEADER_BYTES] {
        return Err(KernelCheckpointError::Corrupt);
    }
    let parsed: Value = serde_json::from_slice(payload).map_err(|_| KernelCheckpointError::Invalid)?;
    let root = parsed.as_object().ok_or(KernelCheckpointError::Invalid)?;
    let history_value = root
        .get("history")
        .and_then(Value::as_array)
        .ok_or(KernelCheckpointError::Invalid)?;
    if history_value.len() > MAX_HISTORY_TURNS {
        return Err(KernelCheckpointError::Invalid);
    }
    let mut history = Vec::with_capacity(history_value.len());
    for turn in history_value {
        history.push(parse_durable_turn(turn).map_err(|_| KernelCheckpointError::Invalid)?);
    }
    let usage: ProviderUsage =
        serde_json::from_value(root.get("usage").cloned().ok_or(KernelCheckpointError::Invalid)?)
            .map_err(|_| KernelCheckpointError::Invalid)?;
    let context = root.get("context").map(CheckpointContext::from_json).transpose()?;
    Ok(DecodedCheckpoint {
        history,
        usage,
        context,
    })
}

/// Decodes a base64 kernel checkpoint from JSON-RPC params.
///
/// # Errors
///
/// Returns [`KernelCheckpointError`] when decoding fails.
pub fn decode_base64(text: &str) -> Result<(Vec<HistoryTurn>, ProviderUsage), KernelCheckpointError> {
    let decoded = decode_base64_with_context(text)?;
    Ok((decoded.history, decoded.usage))
}

/// Decodes context from JSON-RPC checkpoint bytes with an encoded-size guard.
///
/// # Errors
/// Returns an error for invalid or oversized checkpoint text.
pub fn decode_base64_with_context(text: &str) -> Result<DecodedCheckpoint, KernelCheckpointError> {
    if text.len() > MAX_CHECKPOINT_BYTES.div_ceil(3) * 4 {
        return Err(KernelCheckpointError::TooLarge);
    }
    let bytes = base64::decode(text).map_err(|_| KernelCheckpointError::Invalid)?;
    decode_with_context(&bytes)
}

#[cfg(test)]
mod tests;
