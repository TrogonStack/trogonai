use serde::{Deserialize, Serialize};

use crate::{LeaseAttemptIdentity, LeaseId, WorkerId};

/// What a worker asks the broker: which of these leases are still mine, and these attempts I lost.
///
/// `lost` is omitted when empty and defaults to empty when absent.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkerAuthorityRequest {
    pub worker_id: WorkerId,
    pub lease_ids: Vec<LeaseId>,
    /// Attempts whose backend resource the worker lost, or can no longer vouch for, and wants the broker to end.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lost: Vec<LeaseAttemptIdentity>,
}
