//! Opaque, acknowledged storage for portable session journals.

use std::num::NonZeroU64;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use trogonai_harness_types::hash::ContentHash;

mod constants;
pub use constants::{MAX_LOAD_BYTES, MAX_LOAD_EVENTS};

/// A host-owned journal namespace.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct JournalId(String);

impl JournalId {
    /// Validates a nonempty identity bounded to 128 UTF-8 bytes.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalStoreError> {
        let value = value.into();
        if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
            return Err(JournalStoreError::Invalid);
        }
        Ok(Self(value))
    }

    /// The host namespace.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for JournalId {
    type Error = JournalStoreError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<JournalId> for String {
    fn from(value: JournalId) -> Self {
        value.0
    }
}

/// A monotonically increasing writer epoch, chosen by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JournalEpoch(NonZeroU64);

impl JournalEpoch {
    /// Names a host writer epoch.
    #[must_use]
    pub const fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    /// The epoch number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }

    /// Advances the epoch without wrapping.
    pub fn successor(self) -> Result<Self, JournalStoreError> {
        self.get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .map(Self)
            .ok_or(JournalStoreError::Invalid)
    }
}

/// The durable position of a journal prefix; zero means an empty prefix.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JournalSequence(u64);

impl JournalSequence {
    /// Names a stored prefix position.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The prefix position.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Advances the prefix without wrapping.
    pub fn successor(self) -> Result<Self, JournalStoreError> {
        self.0.checked_add(1).map(Self).ok_or(JournalStoreError::Invalid)
    }
}

/// An append precondition and acknowledged durable prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalCursor {
    /// The host writer epoch.
    pub epoch: JournalEpoch,
    /// The last durable event.
    pub sequence: JournalSequence,
}

impl JournalCursor {
    /// Where every journal starts: the first epoch, with nothing durable.
    pub const INITIAL: Self = Self {
        epoch: JournalEpoch::new(NonZeroU64::MIN),
        sequence: JournalSequence::new(0),
    };

    /// The receipt required for the next append.
    pub fn successor(self) -> Result<Self, JournalStoreError> {
        Ok(Self {
            sequence: self.sequence.successor()?,
            ..self
        })
    }
}

/// Hard bounds for a complete snapshot-tail load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadBounds {
    bytes: usize,
    events: usize,
}

impl Default for LoadBounds {
    fn default() -> Self {
        Self {
            bytes: MAX_LOAD_BYTES,
            events: MAX_LOAD_EVENTS,
        }
    }
}

impl LoadBounds {
    /// Builds bounds within the portable protocol limits.
    pub fn new(bytes: usize, events: usize) -> Result<Self, JournalStoreError> {
        if bytes == 0 || bytes > MAX_LOAD_BYTES || events == 0 || events > MAX_LOAD_EVENTS {
            return Err(JournalStoreError::Invalid);
        }
        Ok(Self { bytes, events })
    }

    /// Maximum combined snapshot and tail bytes.
    #[must_use]
    pub const fn bytes(self) -> usize {
        self.bytes
    }

    /// Maximum tail events.
    #[must_use]
    pub const fn events(self) -> usize {
        self.events
    }
}

/// A complete opaque snapshot and tail ending at `cursor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalLoad {
    /// The current host epoch and durable prefix position.
    pub cursor: JournalCursor,
    /// A compacted prefix, interpreted only by the kernel.
    pub snapshot: Option<Vec<u8>>,
    /// Ordered events strictly after the snapshot's prefix.
    pub events: Vec<Vec<u8>>,
}

/// Why the host could not acknowledge a journal operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JournalStoreError {
    /// The writer epoch or expected position has been superseded.
    #[error("journal writer fenced")]
    Fenced,
    /// A retry reused a position with different bytes.
    #[error("conflicting journal append")]
    ConflictingAppend,
    /// Storage failed, possibly after persisting the operation.
    #[error("journal storage unavailable")]
    Unavailable,
    /// The complete load would exceed its bounds.
    #[error("journal load too large")]
    TooLarge,
    /// A namespace, bound, cursor, or stored state was invalid.
    #[error("invalid journal store request")]
    Invalid,
    /// The store does not keep blobs beside its journals.
    #[error("journal store keeps no blobs")]
    BlobsUnsupported,
}

/// Host-owned durable storage. Implementations must compare cursors atomically.
///
/// A successful append acknowledges durability before returning. An exact retry
/// of the most recent append returns its original receipt without another write.
/// Different bytes at the same position conflict. Epoch changes fence all older
/// writers, including retries and checkpoints. Errors may have persisted bytes;
/// callers must reopen instead of continuing from an unacknowledged cursor.
#[async_trait]
pub trait JournalStore: Send + Sync {
    /// Loads a complete snapshot and tail, or fails without truncating them.
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError>;

    /// Stores opaque event bytes at `expected.successor()` after cursor checks.
    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError>;

    /// Atomically replaces the prefix through `expected` with an opaque snapshot.
    /// Tail deletion occurs only after the snapshot is durable. The host must
    /// reject a superseded cursor and retain append retry identity across compaction.
    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError>;

    /// The largest snapshot or event this store writes as one record. The
    /// kernel names history turns as blobs in a larger snapshot or history
    /// replacement. The default sets no limit of the store's own, so records
    /// stay inline up to the kernel's event bound; a store whose records are
    /// smaller, such as a message broker's, reports its size.
    fn max_record_bytes(&self) -> usize {
        usize::MAX
    }

    /// Keeps `bytes` beside the journal, named by their digest, so events can
    /// name large payloads instead of repeating them. Storing the same bytes
    /// again changes nothing. A store that keeps no blobs refuses, and the
    /// kernel then keeps what fits in the event itself. A blob that a snapshot
    /// or event names as a history turn must stay readable while that record
    /// does: a journal whose named turn is missing does not open.
    async fn put_blob(&self, _id: &JournalId, _digest: &ContentHash, _bytes: &[u8]) -> Result<(), JournalStoreError> {
        Err(JournalStoreError::BlobsUnsupported)
    }

    /// The bytes stored under `digest`, or `None` when nothing is stored there.
    async fn get_blob(&self, _id: &JournalId, _digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        Ok(None)
    }

    /// Publishes a blob only while the host-issued writer epoch is current.
    /// The epoch check and publication must share the store's atomic write scope.
    async fn put_blob_at_epoch(
        &self,
        _id: &JournalId,
        _epoch: JournalEpoch,
        _digest: &ContentHash,
        _bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        Err(JournalStoreError::BlobsUnsupported)
    }

    /// Reads a blob only while the host-issued reader epoch is current.
    /// The epoch check and read must share the store's atomic access scope.
    async fn get_blob_at_epoch(
        &self,
        _id: &JournalId,
        _epoch: JournalEpoch,
        _digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        Err(JournalStoreError::BlobsUnsupported)
    }
}
