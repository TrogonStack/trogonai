use std::collections::BTreeMap;

use serde::Deserialize;

use crate::MachineId;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Runtime {
    #[serde(default)]
    pub ready: bool,
    #[serde(default, rename = "processesPreserved")]
    pub processes_preserved: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MachineSpec {
    pub vcpus: u32,
    #[serde(rename = "memMiB")]
    pub mem_mib: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Storage {
    #[serde(rename = "mountPath")]
    pub mount_path: String,
}

/// An InstaBox machine as the API reports it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Machine {
    pub id: MachineId,
    #[serde(default)]
    pub name: String,
    pub state: MachineState,
    #[serde(default)]
    pub desired_state: MachineState,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default)]
    pub runtime: Runtime,
    #[serde(default)]
    pub spec: Option<MachineSpec>,
    #[serde(default)]
    pub storage: Option<Storage>,
    #[serde(default)]
    pub operation_id: Option<String>,
}

impl Machine {
    pub fn metadata(&self, key: &str) -> Option<&str> {
        self.metadata.get(key).map(String::as_str)
    }

    pub fn owned_by(&self, owner: &str) -> bool {
        self.metadata(META_OWNER) == Some(owner)
    }
}

use crate::MachineState;
use crate::constants::META_OWNER;
