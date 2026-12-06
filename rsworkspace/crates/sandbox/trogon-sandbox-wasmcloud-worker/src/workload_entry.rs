use std::collections::BTreeMap;

use serde::Deserialize;

use crate::{WorkloadOwnership, WorkloadStatus};

/// One row of `GET /v1/workloads`: the workload's identity and its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadEntry {
    pub namespace: String,
    pub name: String,
    /// The annotations the workload was applied with, which is how ownership is told.
    pub annotations: BTreeMap<String, String>,
    pub status: WorkloadStatus,
    /// How the host proves who placed it.
    pub ownership: WorkloadOwnership,
}

#[derive(Deserialize)]
struct Wire {
    workload: WireWorkload,
    status: WorkloadStatus,
}

#[derive(Deserialize)]
struct WireWorkload {
    metadata: WireMetadata,
}

#[derive(Deserialize)]
struct WireMetadata {
    name: String,
    namespace: String,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
}

impl<'de> Deserialize<'de> for WorkloadEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        Ok(Self {
            namespace: wire.workload.metadata.namespace,
            name: wire.workload.metadata.name,
            annotations: wire.workload.metadata.annotations,
            status: wire.status,
            ownership: WorkloadOwnership::Annotations,
        })
    }
}
