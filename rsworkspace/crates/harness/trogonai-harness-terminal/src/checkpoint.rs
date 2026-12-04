//! Saved screens, and what is left when one cannot be used.
//!
//! A checkpoint is a screen written down at a point in a session's output, so
//! the screen can be handed back later without replaying everything before it.
//! The envelope is the part that travels beside the payload and says what the
//! payload should turn out to be.

use std::num::{NonZeroU16, NonZeroU32};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cursor::RawCursor;
use crate::limits::MAX_CHECKPOINT_PAYLOAD_BYTES;

/// The fingerprint of a checkpoint payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CheckpointChecksum([u8; 32]);

impl CheckpointChecksum {
    /// The fingerprint of these bytes.
    #[must_use]
    pub fn of(payload: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(payload);
        Self(hasher.finalize().into())
    }

    /// The fingerprint itself.
    #[must_use]
    pub const fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Reads a fingerprint that was written down somewhere.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

/// A checkpoint header that describes nothing that could be read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a checkpoint payload of {length} bytes is larger than a checkpoint may be")]
pub struct CheckpointTooLargeError {
    /// How large the header said the payload was.
    pub length: u32,
}

/// The name [`CheckpointTooLargeError`] had before every error type ended in `Error`.
pub type CheckpointTooLarge = CheckpointTooLargeError;

/// A payload that is not the one an envelope describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum CheckpointMismatchError {
    /// The payload is not as long as the envelope said.
    #[error("this payload is not the length the checkpoint was written with")]
    Length,
    /// The payload is the right length but not the right bytes.
    #[error("this payload is not the one the checkpoint was written from")]
    Checksum,
}

/// The name [`CheckpointMismatchError`] had before every error type ended in `Error`.
pub type CheckpointMismatch = CheckpointMismatchError;

/// What travels beside a saved screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "CheckpointEnvelopeWire", into = "CheckpointEnvelopeWire")]
pub struct CheckpointEnvelope {
    engine_schema_revision: NonZeroU16,
    applied_cursor: RawCursor,
    payload_len: NonZeroU32,
    checksum: CheckpointChecksum,
}

impl CheckpointEnvelope {
    /// An envelope, if it describes a payload that could exist.
    ///
    /// # Errors
    ///
    /// [`CheckpointTooLargeError`] when the length is beyond what a checkpoint is
    /// allowed to be.
    pub fn new(
        engine_schema_revision: NonZeroU16,
        applied_cursor: RawCursor,
        payload_len: NonZeroU32,
        checksum: CheckpointChecksum,
    ) -> Result<Self, CheckpointTooLargeError> {
        if payload_len.get() as usize > MAX_CHECKPOINT_PAYLOAD_BYTES {
            return Err(CheckpointTooLargeError {
                length: payload_len.get(),
            });
        }
        Ok(Self {
            engine_schema_revision,
            applied_cursor,
            payload_len,
            checksum,
        })
    }

    /// Which engine wrote the payload.
    #[must_use]
    pub const fn engine_schema_revision(&self) -> NonZeroU16 {
        self.engine_schema_revision
    }

    /// How far through the session's output the saved screen had been taken.
    #[must_use]
    pub const fn applied_cursor(&self) -> RawCursor {
        self.applied_cursor
    }

    /// How long the payload is.
    #[must_use]
    pub const fn payload_len(&self) -> NonZeroU32 {
        self.payload_len
    }

    /// What the payload should turn out to be.
    #[must_use]
    pub const fn checksum(&self) -> CheckpointChecksum {
        self.checksum
    }

    /// Whether these bytes are the payload this envelope was written for.
    ///
    /// # Errors
    ///
    /// [`CheckpointMismatchError`] when the payload is the wrong length or the
    /// wrong bytes.
    pub fn verify(&self, payload: &[u8]) -> Result<(), CheckpointMismatchError> {
        if payload.len() != self.payload_len.get() as usize {
            return Err(CheckpointMismatchError::Length);
        }
        if CheckpointChecksum::of(payload) == self.checksum {
            Ok(())
        } else {
            Err(CheckpointMismatchError::Checksum)
        }
    }

    /// Whether the saved screen sits at or behind where the output has reached.
    ///
    /// A checkpoint taken on a different segment, or one taken further along
    /// than the output has gone, describes a screen that cannot be caught up to
    /// what has been read.
    #[must_use]
    pub fn anchored_at(&self, output_cursor: RawCursor) -> bool {
        self.applied_cursor.segment() == output_cursor.segment()
            && self.applied_cursor.offset() <= output_cursor.offset()
    }
}

/// Why a saved screen cannot be handed back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenUnavailableReason {
    /// Nothing was ever written down.
    Missing,
    /// Something was written down and is not readable.
    Corrupt,
    /// It was written by an engine this one cannot read.
    UnsupportedSchema,
    /// It was written down and has since been dropped to save room.
    RetentionEvicted,
    /// The output between the checkpoint and now is no longer there.
    RawGap,
    /// The terminal was resized and nothing has been written down since.
    ResizeUncheckpointed,
}

/// What there is to go on when a screen is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenRecovery {
    /// A saved screen, and what it should turn out to be.
    Available(CheckpointEnvelope),
    /// No saved screen, and why.
    Unavailable(ScreenUnavailableReason),
}

/// An envelope as it is written down, which is a description and no promise
/// that the payload it describes could exist.
#[derive(Serialize, Deserialize)]
struct CheckpointEnvelopeWire {
    engine_schema_revision: NonZeroU16,
    applied_cursor: RawCursor,
    payload_len: NonZeroU32,
    checksum: CheckpointChecksum,
}

impl TryFrom<CheckpointEnvelopeWire> for CheckpointEnvelope {
    type Error = CheckpointTooLargeError;

    fn try_from(wire: CheckpointEnvelopeWire) -> Result<Self, Self::Error> {
        Self::new(
            wire.engine_schema_revision,
            wire.applied_cursor,
            wire.payload_len,
            wire.checksum,
        )
    }
}

impl From<CheckpointEnvelope> for CheckpointEnvelopeWire {
    fn from(envelope: CheckpointEnvelope) -> Self {
        Self {
            engine_schema_revision: envelope.engine_schema_revision,
            applied_cursor: envelope.applied_cursor,
            payload_len: envelope.payload_len,
            checksum: envelope.checksum,
        }
    }
}

#[cfg(test)]
mod tests;
