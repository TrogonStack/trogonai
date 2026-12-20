use kube::core::DynamicObject;
use serde_json::Value;
use trogon_sandbox_contract::{GuestArchitecture, WorkerId};
use trogon_sandbox_cosign::CosignVerifier;
use trogon_sandbox_oci::OciClientConfig;
use trogon_sandbox_volumes::VolumeClientConfig;

use crate::WarmPoolConfig;

/// Runtime configuration of the KubeVirt worker.
#[derive(Debug, Clone)]
pub struct KubeVirtConfig {
    pub namespace: String,
    pub default_image: String,
    pub storage_class: Option<String>,
    pub snapshot_registry: String,
    pub worker_id: WorkerId,
    pub disk_size_gi: u32,
    pub bootstrap_ssh_pubkey: Option<String>,
    pub s3_secret_name: Option<String>,
    pub restore_bucket_prefix: String,
    pub oci: OciClientConfig,
    pub cosign_verifier: Option<CosignVerifier>,
    pub volume: Option<VolumeClientConfig>,
    pub warm_pool: WarmPoolConfig,
    /// The architecture every VM is created with and the worker advertises. `None` takes the cluster's default and
    /// advertises none.
    pub guest_architecture: Option<GuestArchitecture>,
}

impl KubeVirtConfig {
    /// The root disk size as a Kubernetes quantity, never below one gibibyte.
    pub fn disk_size_quantity(&self) -> String {
        format!("{}Gi", self.disk_size_gi.max(1))
    }

    /// Whether `vm` has this worker's configured architecture. Workers for different architectures can share a
    /// namespace, and so see each other's warm VMs.
    pub fn serves_vm(&self, vm: &DynamicObject) -> bool {
        let architecture = vm
            .data
            .pointer("/spec/template/spec/architecture")
            .and_then(Value::as_str);
        self.guest_architecture
            .is_none_or(|own| architecture == Some(own.as_str()))
    }
}
