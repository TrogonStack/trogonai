use std::collections::BTreeMap;

use serde::Deserialize;

use crate::constants::CODE_MEMORY_NOT_SAVED;
use crate::{InstanceId, InstanceStatus, PublicPort, StatusReason};

/// An Agent37 instance as the API reports it.
#[derive(Debug, Clone, Deserialize)]
pub struct Instance {
    pub id: InstanceId,
    pub status: InstanceStatus,
    #[serde(default)]
    pub mount_path: Option<String>,
    #[serde(default)]
    metadata: Option<BTreeMap<String, serde_json::Value>>,
    #[serde(default)]
    public_ports: Option<Vec<PublicPort>>,
    #[serde(default)]
    status_reason: Option<StatusReason>,
}

impl Instance {
    /// A string entry of the instance's metadata.
    pub fn metadata(&self, key: &str) -> Option<&str> {
        self.metadata.as_ref()?.get(key)?.as_str()
    }

    /// Whether the last sleep could not save the instance's memory, so it is asleep without it.
    pub fn memory_not_saved(&self) -> bool {
        self.status_reason
            .as_ref()
            .and_then(|reason| reason.code.as_deref())
            .is_some_and(|code| code == CODE_MEMORY_NOT_SAVED)
    }

    pub fn public_ports(&self) -> &[PublicPort] {
        self.public_ports.as_deref().unwrap_or_default()
    }
}
