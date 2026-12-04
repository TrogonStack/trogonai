use serde::{Deserialize, Serialize};

use crate::washlet::LocalResources;
use crate::washlet::u64_string;

/// `Service`: the long running component of a workload. This worker never sets one, because the
/// runner is a plain component that answers HTTP calls.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Service {
    pub image: String,
    pub local_resources: LocalResources,
    #[serde(with = "u64_string", skip_serializing_if = "u64_string::is_zero")]
    pub max_restarts: u64,
}
