use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::constants::COMPONENT_NAME;
use crate::washlet::{Component, LocalResources, Service, WitInterface, WitWorld};
use crate::{WorkloadName, WorkloadRenderInput};

/// `Workload`: the unit a washlet starts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Workload {
    pub namespace: String,
    pub name: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<Service>,
    pub wit_world: WitWorld,
}

impl Workload {
    /// Renders the workload for one attempt, from the same inputs as the Desktop workload.
    ///
    /// The memory limit is set because a washlet may enforce it; the guest's memories are capped
    /// before composition either way. No unsigned annotation: a washlet does not verify signatures.
    pub fn render(input: &WorkloadRenderInput<'_>) -> Self {
        let name: WorkloadName = input.name();
        Self {
            namespace: input.namespace.to_string(),
            name: name.to_string(),
            annotations: input.ownership_annotations(),
            service: None,
            wit_world: WitWorld {
                components: vec![Component {
                    name: COMPONENT_NAME.to_string(),
                    image: input.image.to_string(),
                    local_resources: LocalResources {
                        memory_limit_mb: i32::try_from(input.memory_mib.get()).unwrap_or(i32::MAX),
                        environment: input.environment(),
                        allowed_hosts: input.allowed_hosts.to_vec(),
                        ..LocalResources::default()
                    },
                    pool_size: 0,
                    max_invocations: 0,
                }],
                host_interfaces: vec![WitInterface {
                    namespace: "wasi".to_string(),
                    package: "http".to_string(),
                    version: "0.3.0".to_string(),
                    interfaces: vec!["handler".to_string()],
                    config: BTreeMap::from([("host".to_string(), input.ingress_host())]),
                    name: String::new(),
                }],
            },
        }
    }
}
