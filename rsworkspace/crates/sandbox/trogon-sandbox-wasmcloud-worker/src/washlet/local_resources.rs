use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// `LocalResources`: what one component may use.
///
/// `environment` is mapped to `wasi:cli/environment`, which is where the runner reads its token.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalResources {
    #[serde(skip_serializing_if = "is_zero")]
    pub memory_limit_mb: i32,
    #[serde(skip_serializing_if = "is_zero")]
    pub cpu_limit: i32,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub config: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub environment: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
}

fn is_zero(value: &i32) -> bool {
    *value == 0
}
