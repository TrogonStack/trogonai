use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::WorkloadRenderInput;
use crate::constants::{COMPONENT_NAME, UNSIGNED_ANNOTATION};

const API_VERSION: &str = "runtime.wasmcloud.dev/v1alpha1";
const KIND: &str = "Workload";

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
            api_version: API_VERSION.to_string(),
            kind: KIND.to_string(),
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
mod tests {
    use std::num::NonZeroU32;

    use super::*;
    use crate::constants::TOKEN_ENV;

    fn render(allow_unsigned: bool) -> DesktopWorkload {
        let env = BTreeMap::from([("A".to_string(), "b".to_string())]);
        DesktopWorkload::render(&WorkloadRenderInput {
            namespace: "trogon-sandbox",
            worker_id: "w1",
            lease_id: "l1",
            attempt: "3",
            image: "oci.localhost:8200/x/y:t@sha256:abc",
            env: &env,
            run_token: "tok",
            ingress_domain: "localhost",
            allow_unsigned,
            memory_mib: NonZeroU32::new(64).expect("non-zero"),
            allowed_hosts: &[],
        })
    }

    #[test]
    fn renders_the_verified_flat_shape() {
        let json = serde_json::to_value(render(true)).expect("serializes");
        assert_eq!(
            json,
            serde_json::json!({
                "apiVersion": "runtime.wasmcloud.dev/v1alpha1",
                "kind": "Workload",
                "metadata": {
                    "name": "lease-l1-a3",
                    "namespace": "trogon-sandbox",
                    "annotations": {
                        "desktop.cosmonic.com/unsafe-allow-unsigned": "true",
                        "trogon.sandbox/attempt": "3",
                        "trogon.sandbox/lease": "l1",
                        "trogon.sandbox/worker": "w1"
                    }
                },
                "spec": {
                    "hostInterfaces": [{
                        "namespace": "wasi", "package": "http", "interfaces": ["handler"],
                        "config": {"host": "lease-l1-a3.localhost"}
                    }],
                    "components": [{
                        "name": "guest",
                        "image": "oci.localhost:8200/x/y:t@sha256:abc",
                        "poolSize": 0,
                        "localResources": {
                            "allowedHosts": [],
                            "environment": {"config": {"A": "b", "TROGON_RUN_TOKEN": "tok"}}
                        }
                    }]
                }
            })
        );
    }

    #[test]
    fn omits_the_unsigned_annotation_unless_allowed_but_always_marks_ownership() {
        let json = serde_json::to_value(render(false)).expect("serializes");
        assert_eq!(
            json["metadata"]["annotations"],
            serde_json::json!({"trogon.sandbox/attempt": "3", "trogon.sandbox/lease": "l1", "trogon.sandbox/worker": "w1"})
        );
    }

    #[test]
    fn never_sets_a_memory_limit() {
        let text = serde_json::to_string(&render(true)).expect("serializes");
        assert!(!text.contains("memoryLimit"));
    }

    #[test]
    fn the_run_token_overrides_a_spec_env_of_the_same_name() {
        let env = BTreeMap::from([(TOKEN_ENV.to_string(), "spoof".to_string())]);
        let w = DesktopWorkload::render(&WorkloadRenderInput {
            namespace: "n",
            worker_id: "w",
            lease_id: "l",
            attempt: "1",
            image: "i",
            env: &env,
            run_token: "real",
            ingress_domain: "localhost",
            allow_unsigned: false,
            memory_mib: NonZeroU32::new(64).expect("non-zero"),
            allowed_hosts: &[],
        });
        assert_eq!(
            w.spec.components[0].local_resources.environment.config[TOKEN_ENV],
            "real"
        );
    }
}
