use std::collections::BTreeMap;

use serde::Deserialize;

use crate::{InstanceId, InstanceStatus, PublicPort};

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
}

impl Instance {
    /// A string entry of the instance's metadata.
    pub fn metadata(&self, key: &str) -> Option<&str> {
        self.metadata.as_ref()?.get(key)?.as_str()
    }

    pub fn public_ports(&self) -> &[PublicPort] {
        self.public_ports.as_deref().unwrap_or_default()
    }
}
