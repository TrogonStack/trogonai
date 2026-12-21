use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{LeaseId, LiveSnapshotEntry, OciArtifactRef, SnapshotGeneration, TenantId};

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct SnapshotDeletionClaim {
    pub tenant: TenantId,
    pub reference: OciArtifactRef,
    pub generation: SnapshotGeneration,
    pub lease_id: LeaseId,
    pub claim_id: String,
    /// When the deletion was claimed; a claim still pending long after this was abandoned by its holder. Claims stored
    /// before this was recorded read as claimed at the epoch, so any still pending are finished on the next sweep.
    /// A completed receipt no longer needs it and keeps the epoch, which is left out of the stored row: otherwise every
    /// receipt a row already held would grow it on its next write, and a row near its cap could not be written again.
    #[serde(default = "unix_epoch", skip_serializing_if = "is_unix_epoch")]
    pub claimed_at: SystemTime,
    pub sequence: u64,
    pub entry: LiveSnapshotEntry,
    pub charged: bool,
    pub completed: bool,
    pub projection_revision: u64,
}

fn unix_epoch() -> SystemTime {
    SystemTime::UNIX_EPOCH
}

fn is_unix_epoch(at: &SystemTime) -> bool {
    *at == SystemTime::UNIX_EPOCH
}
