use serde::{Deserialize, Serialize};

use crate::washlet::WorkloadStatus;

/// `WorkloadStartResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkloadStartResponse {
    pub workload_status: WorkloadStatus,
}

/// `WorkloadStatusResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkloadStatusResponse {
    pub workload_status: WorkloadStatus,
}

/// `WorkloadStopResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkloadStopResponse {
    pub workload_status: WorkloadStatus,
}
