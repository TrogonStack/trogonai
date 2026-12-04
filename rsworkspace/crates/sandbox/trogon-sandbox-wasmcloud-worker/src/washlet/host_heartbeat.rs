use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::constants::HOST_GROUP_LABEL;
use crate::washlet::{WitInterface, u64_string};

/// `HostHeartbeat`, published on `runtime.operator.heartbeat.<host_id>`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HostHeartbeat {
    pub id: String,
    pub hostname: String,
    pub friendly_name: String,
    pub version: String,
    pub labels: BTreeMap<String, String>,
    /// RFC 3339.
    pub started_at: String,
    pub os_arch: String,
    pub os_name: String,
    pub os_kernel: String,
    pub system_cpu_usage: f32,
    #[serde(with = "u64_string", skip_serializing_if = "u64_string::is_zero")]
    pub system_memory_total: u64,
    #[serde(with = "u64_string", skip_serializing_if = "u64_string::is_zero")]
    pub system_memory_free: u64,
    #[serde(with = "u64_string", skip_serializing_if = "u64_string::is_zero")]
    pub component_count: u64,
    #[serde(with = "u64_string", skip_serializing_if = "u64_string::is_zero")]
    pub workload_count: u64,
    pub imports: Vec<WitInterface>,
    pub exports: Vec<WitInterface>,
    pub http_port: u32,
    pub environment: String,
}

impl HostHeartbeat {
    /// The host group the host was started in (`wash host --host-group`), which it advertises as a
    /// label.
    pub fn host_group(&self) -> Option<&str> {
        self.labels.get(HOST_GROUP_LABEL).map(String::as_str)
    }
}
