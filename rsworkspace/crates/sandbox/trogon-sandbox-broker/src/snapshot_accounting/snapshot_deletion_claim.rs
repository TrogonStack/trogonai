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
    #[serde(default = "unix_epoch")]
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
