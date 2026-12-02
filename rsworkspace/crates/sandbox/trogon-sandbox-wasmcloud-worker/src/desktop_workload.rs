use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::WorkloadRenderInput;
use crate::constants;
use crate::constants::{COMPONENT_NAME, UNSIGNED_ANNOTATION};

/// Cosmonic Desktop's flat Workload document, as POSTed to `/v1/workloads`.
///
/// `memoryLimitMb` is deliberately absent: Desktop does not enforce it, the memory budget is enforced
/// by capping the guest's linear memories before composition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopWorkload {
    pub api_version: String,
    pub kind: String,
    pub metadata: WorkloadMetadata,
    pub spec: WorkloadSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadMetadata {
    pub name: String,
    pub namespace: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadSpec {
    pub host_interfaces: Vec<HostInterface>,
    pub components: Vec<WorkloadComponent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInterface {
    pub namespace: String,
    pub package: String,
    pub interfaces: Vec<String>,
    pub config: HostInterfaceConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInterfaceConfig {
    pub host: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadComponent {
    pub name: String,
    pub image: String,
    pub pool_size: u32,
    pub local_resources: LocalResources,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalResources {
    pub allowed_hosts: Vec<String>,
    pub environment: ComponentEnvironment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentEnvironment {
    pub config: BTreeMap<String, String>,
}

impl DesktopWorkload {
    /// Renders the workload for one attempt. The name is also the ingress host label.
    pub fn render(input: &WorkloadRenderInput<'_>) -> Self {
        let name = input.name();
        let mut annotations = input.ownership_annotations();
        if input.allow_unsigned {
            annotations.insert(UNSIGNED_ANNOTATION.to_string(), "true".to_string());
        }
        let config = input.environment();
        Self {
            api_version: constants::API_VERSION.to_string(),
            kind: constants::KIND.to_string(),
            metadata: WorkloadMetadata {
                name: name.to_string(),
                namespace: input.namespace.to_string(),
                annotations,
            },
            spec: WorkloadSpec {
                host_interfaces: vec![HostInterface {
                    namespace: "wasi".to_string(),
                    package: "http".to_string(),
                    interfaces: vec!["handler".to_string()],
                    config: HostInterfaceConfig {
                        host: input.ingress_host(),
                    },
                }],
                components: vec![WorkloadComponent {
                    name: COMPONENT_NAME.to_string(),
                    image: input.image.to_string(),
                    pool_size: 0,
                    local_resources: LocalResources {
                        allowed_hosts: input.allowed_hosts.to_vec(),
                        environment: ComponentEnvironment { config },
                    },
                }],
            },
        }
    }

    /// The ingress host this workload answers on.
    pub fn host(&self) -> Option<&str> {
        self.spec.host_interfaces.first().map(|h| h.config.host.as_str())
    }
}

#[cfg(test)]
mod tests;
