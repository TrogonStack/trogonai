use std::collections::BTreeMap;

use serde::Serialize;
use trogon_sandbox_contract::GuestArchitecture;

use crate::DaytonaNetwork;
use crate::lifecycle::LifecyclePolicy;

/// A v2 Linux sandbox created from a Daytona image. Persistence enables stop and start.
#[derive(Debug, Clone, Serialize)]
pub struct NewSandbox {
    pub image: String,
    persistent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_arch: Option<GuestArchitecture>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lifecycle_policy: Option<LifecyclePolicy>,
    #[serde(skip_serializing_if = "DaytonaNetwork::is_empty")]
    pub network_policy: DaytonaNetwork,
}

impl NewSandbox {
    pub fn new(image: impl Into<String>) -> Self {
        Self {
            image: image.into(),
            persistent: true,
            cpu_arch: None,
            env: BTreeMap::new(),
            labels: BTreeMap::new(),
            region_id: None,
            lifecycle_policy: None,
            network_policy: DaytonaNetwork::default(),
        }
    }
}
