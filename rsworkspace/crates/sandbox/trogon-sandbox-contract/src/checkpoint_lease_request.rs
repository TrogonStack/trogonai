use crate::{LeaseId, TenantId};
use serde::{Deserialize, Serialize};

/// Checkpoint a running lease on its owning worker.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointLeaseRequest {
    pub tenant: TenantId,
    pub lease_id: LeaseId,
}
