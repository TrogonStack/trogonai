//! The in-adapter state projection and snapshot boundary.
//!
//! The projection is an in-memory view of one Rex host. It is rebuilt from Rex
//! after every adapter start and every Rex reconnect, and each rebuild starts
//! a new state epoch. It is not persisted in v1.

use async_trait::async_trait;
use bytes::Bytes;

use crate::subjects::SessionKey;

mod memory;
mod rebuild;

pub use memory::{InMemoryProjection, ProjectionConfig};
pub use rebuild::{
    EventPipeline, PipelineError, RebuildOutcome, RebuildReason, RexBlockState, RexClientStateSource, RexSessionState,
    RexState, StateSource, StateSourceError,
};

/// Identifies one lineage of projection state. A change forces consumers to
/// discard their projection and read a fresh snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StateEpoch(String);

impl StateEpoch {
    pub fn new(value: impl Into<String>) -> Result<Self, ProjectionError> {
        let value = value.into();
        if value.is_empty() {
            return Err(ProjectionError::EmptyStateEpoch);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for StateEpoch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The JetStream stream sequence of the last event reflected in a projection
/// or snapshot. Zero means no event has been applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HostRevision(u64);

impl HostRevision {
    pub const ZERO: Self = Self(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl std::fmt::Display for HostRevision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProjectionState {
    Rebuilding,
    Live,
    Resyncing,
}

/// Pins all pages of one immutable snapshot for the snapshot TTL.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SnapshotId(String);

impl SnapshotId {
    pub fn new(value: impl Into<String>) -> Result<Self, ProjectionError> {
        let value = value.into();
        if value.is_empty() {
            return Err(ProjectionError::EmptySnapshotId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRequest {
    pub session: Option<SessionKey>,
    pub snapshot_id: Option<SnapshotId>,
    pub part: u32,
}

impl SnapshotRequest {
    pub const fn first_page() -> Self {
        Self {
            session: None,
            snapshot_id: None,
            part: 0,
        }
    }
}

/// One page of a deterministic HostSnapshot or SessionSnapshot payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotPage {
    pub snapshot_id: SnapshotId,
    pub state_epoch: StateEpoch,
    pub host_revision: HostRevision,
    pub rex_instance_id: String,
    pub part: u32,
    pub parts: u32,
    pub sha256: String,
    pub payload: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProjectionError {
    #[error("projection is not implemented: {0}")]
    NotImplemented(&'static str),
    #[error("state epoch must not be empty")]
    EmptyStateEpoch,
    #[error("snapshot id must not be empty")]
    EmptySnapshotId,
    #[error("projection is rebuilding and cannot serve a snapshot")]
    Unavailable,
    #[error("snapshot expired; start a new snapshot")]
    SnapshotExpired,
    #[error("projection state epoch changed during the operation")]
    StateEpochMismatch,
    #[error("session {0:?} is not present in the projection")]
    SessionNotFound(String),
    #[error("snapshot part {part} is outside the snapshot's {parts} parts")]
    InvalidPart { part: u32, parts: u32 },
}

/// Serves a consistent projection snapshot.
///
/// Implementations must serialize event publication and projection updates
/// under one lock, hold that lock while waiting for the JetStream PubAck, and
/// apply the event at the acknowledged sequence. A snapshot taken under the
/// same lock therefore contains exactly the events reflected by its
/// `host_revision`. Implementations must return [`ProjectionError::Unavailable`]
/// rather than serve a snapshot that cannot be stitched.
#[async_trait]
pub trait Projection: Send + Sync {
    fn state(&self) -> ProjectionState;
    fn host_revision(&self) -> HostRevision;
    fn state_epoch(&self) -> StateEpoch;
    async fn snapshot(&self, request: SnapshotRequest) -> Result<SnapshotPage, ProjectionError>;
}

#[cfg(test)]
mod tests;
