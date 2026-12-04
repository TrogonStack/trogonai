use serde::{Deserialize, Serialize};

use crate::{LeaseId, LostLeaseAnswer, OwnedLease};

/// What the broker says about the leases a worker asked about. A lease in neither list is unknown to the broker.
///
/// `not_assigned` and `lost` default to empty when absent, and `lost` is omitted when empty.
#[derive(Debug, Default, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkerAuthorityResponse {
    /// Leases still assigned to the asker.
    pub owned: Vec<OwnedLease>,
    /// Leases the broker recorded but assigned to another worker, or finished.
    #[serde(default)]
    pub not_assigned: Vec<LeaseId>,
    /// One answer for each attempt the request reported lost.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lost: Vec<LostLeaseAnswer>,
}
