use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// `WitInterface`: a host interface a workload is bound to, or one a host advertises.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WitInterface {
    pub namespace: String,
    pub package: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    pub interfaces: Vec<String>,
    /// Workload specific configuration. For `wasi:http` it carries `host`, the ingress host the
    /// workload answers on.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub config: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
}
