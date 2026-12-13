//! Reading and writing a session's saved screen as one file's bytes.
//!
//! `checkpoint_envelopes_equal` is dropped: [`CheckpointEnvelope`] already
//! derives equality, so the byte-by-byte comparison it hand-rolled is `==`.
//! `Checkpoint.deinit` is dropped: ownership replaces bookkeeping, so the
//! payload's `Vec<u8>` frees itself.

use std::num::{NonZeroU16, NonZeroU32, NonZeroU64};

use crate::checkpoint::{CheckpointChecksum, CheckpointEnvelope, CheckpointMismatchError, CheckpointTooLargeError};
use crate::cursor::RawCursor;
use crate::limits::MAX_CHECKPOINT_PAYLOAD_BYTES;

use super::{CHECKPOINT_HEADER_BYTES, CHECKPOINT_MAGIC, CHECKPOINT_SCHEMA_VERSION};

/// A saved screen read back from, or about to be written as, one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checkpoint {
    /// What the payload should turn out to be.
    pub envelope: CheckpointEnvelope,
    /// The saved screen itself.
    pub payload: Vec<u8>,
}

/// Bytes that do not hold a checkpoint this build can read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecodeCheckpointError {
    /// Too short, missing the magic, or the header disagrees with the bytes
    /// that follow it.
    #[error("not a checkpoint file")]
    Invalid,
    /// Written by a schema this build does not read.
    #[error("checkpoint schema {found} is not one this build reads")]
    UnsupportedSchema {
        /// The schema version the file actually carried.
        found: u16,
    },
    /// The header says a payload larger than a checkpoint may hold.
    #[error(transparent)]
    TooLarge(#[from] CheckpointTooLargeError),
    /// The payload is not the one the header's checksum was written from.
    #[error("this payload is not the one the checkpoint was written from")]
    ChecksumMismatch,
}

/// The name [`DecodeCheckpointError`] had before every error type ended in `Error`.
pub type DecodeCheckpoint = DecodeCheckpointError;

/// The bytes of one checkpoint file: `envelope`'s header, then `payload`.
///
/// # Errors
///
/// [`CheckpointMismatchError`] when `payload` is not the one `envelope` describes.
pub(crate) fn encode_checkpoint(
    envelope: &CheckpointEnvelope,
    payload: &[u8],
) -> Result<Vec<u8>, CheckpointMismatchError> {
    envelope.verify(payload)?;
    let mut bytes = Vec::with_capacity(CHECKPOINT_HEADER_BYTES + payload.len());
    bytes.extend_from_slice(CHECKPOINT_MAGIC);
    bytes.extend_from_slice(&CHECKPOINT_SCHEMA_VERSION.to_le_bytes());
    bytes.extend_from_slice(&envelope.engine_schema_revision().get().to_le_bytes());
    bytes.extend_from_slice(&envelope.applied_cursor().segment().to_le_bytes());
    bytes.extend_from_slice(&envelope.applied_cursor().offset().to_le_bytes());
    bytes.extend_from_slice(&envelope.payload_len().get().to_le_bytes());
    bytes.extend_from_slice(envelope.checksum().bytes());
    bytes.extend_from_slice(payload);
    Ok(bytes)
}

/// The checkpoint `bytes` holds, if it is a well-formed one this build reads.
///
/// # Errors
///
/// [`DecodeCheckpointError`] when `bytes` is too short, carries the wrong magic or
/// schema version, claims a payload larger than a checkpoint may hold, its
/// length disagrees with what the header says, or its payload does not match
/// the header's checksum.
pub(crate) fn decode_checkpoint(bytes: &[u8]) -> Result<Checkpoint, DecodeCheckpointError> {
    if bytes.len() < CHECKPOINT_HEADER_BYTES || &bytes[0..4] != CHECKPOINT_MAGIC.as_slice() {
        return Err(DecodeCheckpointError::Invalid);
    }
    let schema_version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if schema_version != CHECKPOINT_SCHEMA_VERSION {
        return Err(DecodeCheckpointError::UnsupportedSchema { found: schema_version });
    }
    let engine_schema_revision = u16::from_le_bytes([bytes[6], bytes[7]]);
    let payload_len = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
    if payload_len as usize > MAX_CHECKPOINT_PAYLOAD_BYTES {
        return Err(CheckpointTooLargeError { length: payload_len }.into());
    }
    let expected = CHECKPOINT_HEADER_BYTES + payload_len as usize;
    if bytes.len() != expected {
        return Err(DecodeCheckpointError::Invalid);
    }

    let segment = u64::from_le_bytes(bytes[8..16].try_into().map_err(|_| DecodeCheckpointError::Invalid)?);
    let offset = u64::from_le_bytes(bytes[16..24].try_into().map_err(|_| DecodeCheckpointError::Invalid)?);
    let segment = NonZeroU64::new(segment).ok_or(DecodeCheckpointError::Invalid)?;
    let applied_cursor = RawCursor::new(segment, offset);

    let mut checksum_bytes = [0u8; 32];
    checksum_bytes.copy_from_slice(&bytes[28..60]);
    let checksum = CheckpointChecksum::from_bytes(checksum_bytes);

    let engine_schema_revision = NonZeroU16::new(engine_schema_revision).ok_or(DecodeCheckpointError::Invalid)?;
    let payload_len = NonZeroU32::new(payload_len).ok_or(DecodeCheckpointError::Invalid)?;
    let envelope = CheckpointEnvelope::new(engine_schema_revision, applied_cursor, payload_len, checksum)?;

    let payload = bytes[CHECKPOINT_HEADER_BYTES..].to_vec();
    envelope.verify(&payload).map_err(|mismatch| match mismatch {
        CheckpointMismatchError::Length => DecodeCheckpointError::Invalid,
        CheckpointMismatchError::Checksum => DecodeCheckpointError::ChecksumMismatch,
    })?;
    Ok(Checkpoint { envelope, payload })
}

/// How many bytes a checkpoint's payload should reserve for a screen of
/// `dimensions`.
pub(crate) fn checkpoint_reserve_bytes(dimensions: crate::render::Dimensions) -> u64 {
    dimensions.cell_count() as u64 * 16 + 64 * 1024
}

/// Whether a screen saved at `checkpoint` covers everything between
/// `available_from` and `output_cursor`, with nothing missing in between.
#[must_use]
pub(crate) fn contiguous_after_checkpoint(
    checkpoint: &CheckpointEnvelope,
    available_from: RawCursor,
    output_cursor: RawCursor,
) -> bool {
    if checkpoint.applied_cursor() > output_cursor {
        return false;
    }
    available_from <= checkpoint.applied_cursor()
}

#[cfg(test)]
mod tests;
