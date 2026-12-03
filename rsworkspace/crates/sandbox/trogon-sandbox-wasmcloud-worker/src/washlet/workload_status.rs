use serde::{Deserialize, Serialize};

use crate::washlet::WorkloadState;

/// `WorkloadStatus`: what a host answers about one workload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkloadStatus {
    pub workload_id: String,
    pub workload_state: WorkloadState,
    /// Human readable. On a failed start it carries the host's reason, for example the pull error.
    pub message: String,
}
