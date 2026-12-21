//! The in-adapter state projection and snapshot boundary.
//!
//! The projection is an in-memory view of one Rex host. It is rebuilt from Rex
//! after every adapter start and every Rex reconnect, and each rebuild starts
//! a new state epoch. It is not persisted in v1.

use async_trait::async_trait;
use bytes::Bytes;
use trogon_identity_types::SubjectPrincipal;

use crate::subjects::SessionKey;

mod memory;
mod rebuild;

pub use crate::projection_state::{HostRevision, ProjectionError, ProjectionState, StateEpoch};
pub use memory::{InMemoryProjection, ProjectionConfig};
pub(crate) use rebuild::PendingRebuild;
pub use rebuild::{
    EventPipeline, PipelineError, RebuildOutcome, RebuildReason, RexBlockState, RexClientStateSource, RexSessionState,
    RexState, StateSource, StateSourceError,
};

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
    /// Every page belongs to the principal admitted from the NATS subject.
    pub principal: SubjectPrincipal,
    pub session: Option<SessionKey>,
    pub snapshot_id: Option<SnapshotId>,
    pub part: u32,
}

impl SnapshotRequest {
    pub const fn first_page(principal: SubjectPrincipal) -> Self {
        Self {
            principal,
            session: None,
            snapshot_id: None,
            part: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_page() -> Self {
        Self::first_page(SubjectPrincipal::from_tokens("agent", "build-agent").expect("principal"))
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionIdentity {
    pub host_id: String,
    pub rex_instance_id: String,
    pub rex_version: String,
    pub api_revision: u32,
    pub api_server_revision: u32,
}

/// The position, readiness and Rex identity of the projection at a single instant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionStatus {
    /// The control connection serving this live epoch, if bound to one.
    pub connection_generation: Option<u64>,
    pub state_epoch: StateEpoch,
    pub host_revision: HostRevision,
    pub state: ProjectionState,
    pub identity: Option<ProjectionIdentity>,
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
    /// Capture the epoch, revision and state under a single read lock.
    fn status(&self) -> ProjectionStatus;

    fn state(&self) -> ProjectionState;
    fn host_revision(&self) -> HostRevision;
    fn state_epoch(&self) -> StateEpoch;
    async fn snapshot(&self, request: SnapshotRequest) -> Result<SnapshotPage, ProjectionError>;
}

#[cfg(test)]
mod tests;
