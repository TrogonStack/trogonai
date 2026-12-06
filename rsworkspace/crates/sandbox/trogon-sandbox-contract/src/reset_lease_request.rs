use crate::{CheckpointId, LeaseId, TenantId};
use serde::{Deserialize, Serialize};

/// Reset a running lease on its owning worker.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResetLeaseRequest {
    pub tenant: TenantId,
    pub lease_id: LeaseId,
    /// Omit to restore the state at grant time.
    #[serde(default)]
    pub checkpoint_id: Option<CheckpointId>,
}
