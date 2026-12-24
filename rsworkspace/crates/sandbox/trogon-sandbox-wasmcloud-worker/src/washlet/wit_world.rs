use serde::{Deserialize, Serialize};

use crate::washlet::{Component, WitInterface};

/// `WitWorld`: the components of a workload and the host interfaces they are bound to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WitWorld {
    pub components: Vec<Component>,
    pub host_interfaces: Vec<WitInterface>,
}
