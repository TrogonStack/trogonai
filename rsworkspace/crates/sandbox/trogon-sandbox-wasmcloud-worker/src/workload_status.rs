use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::WorkloadState;

/// The `status` object Desktop returns for a workload. Fields beyond `state` are optional so a
/// host that adds or drops them does not break decoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadStatus {
    pub state: WorkloadState,
    #[serde(default)]
    pub image_digests: BTreeMap<String, String>,
    #[serde(default)]
    pub last_transition: Option<String>,
    #[serde(default)]
    pub observed_revision: Option<u64>,
    #[serde(default)]
    pub restarts: u64,
    #[serde(default)]
    pub invocations_total: u64,
    /// For example `unsigned_allowed`.
    #[serde(default)]
    pub signature: Option<String>,
}

impl WorkloadStatus {
    /// A status that carries only the state, for a host that reports nothing else.
    pub fn of_state(state: WorkloadState) -> Self {
        Self {
            state,
            image_digests: BTreeMap::new(),
            last_transition: None,
            observed_revision: None,
            restarts: 0,
            invocations_total: 0,
            signature: None,
        }
    }
}
