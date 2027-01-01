use std::collections::BTreeMap;

use serde::Deserialize;

use crate::SandboxState;

/// Fields shared by a v2 create operation, a sandbox lookup and a search result.
#[derive(Debug, Clone, Deserialize)]
pub struct SandboxRecord {
    pub id: String,
    #[serde(rename = "status")]
    pub state: Option<SandboxState>,
    pub region_id: Option<String>,
    #[serde(rename = "error")]
    pub error_reason: Option<String>,
    pub labels: Option<BTreeMap<String, String>>,
    pub toolbox_proxy_url: Option<String>,
    pub ssh_gateway_host: Option<String>,
    pub ssh_gateway_port: Option<u16>,
}

impl SandboxRecord {
    /// A pending deletion still occupies capacity.
    pub fn is_live(&self) -> bool {
        self.state != Some(SandboxState::Deleted)
    }

    pub fn carries(&self, labels: &BTreeMap<String, String>) -> bool {
        labels
            .iter()
            .all(|(key, value)| self.labels.as_ref().and_then(|actual| actual.get(key)) == Some(value))
    }
}
