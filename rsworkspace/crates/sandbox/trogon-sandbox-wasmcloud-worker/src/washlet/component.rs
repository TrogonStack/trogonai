use serde::{Deserialize, Serialize};

use crate::washlet::LocalResources;

/// `Component`: one WebAssembly component of a workload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Component {
    pub name: String,
    pub image: String,
    pub local_resources: LocalResources,
    /// Zero builds a fresh instance per call.
    #[serde(skip_serializing_if = "is_zero")]
    pub pool_size: i32,
    #[serde(skip_serializing_if = "is_zero")]
    pub max_invocations: i32,
}

fn is_zero(value: &i32) -> bool {
    *value == 0
}
