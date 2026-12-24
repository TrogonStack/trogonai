use serde::{Deserialize, Serialize};

use crate::washlet::Workload;

/// `WorkloadStartRequest`, sent to `runtime.host.<host_id>.workload.start`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkloadStartRequest {
    pub workload: Workload,
    /// The host's key for the workload. A second start under the same id answers `ERROR` until the
    /// first one is stopped.
    pub workload_id: String,
}
