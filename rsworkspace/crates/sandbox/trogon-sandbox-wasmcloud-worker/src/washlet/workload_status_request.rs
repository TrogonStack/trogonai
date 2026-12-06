use serde::{Deserialize, Serialize};

/// `WorkloadStatusRequest`, sent to `runtime.host.<host_id>.workload.status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkloadStatusRequest {
    pub workload_id: String,
}

/// `WorkloadStopRequest`, sent to `runtime.host.<host_id>.workload.stop`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkloadStopRequest {
    pub workload_id: String,
}
