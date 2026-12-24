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
