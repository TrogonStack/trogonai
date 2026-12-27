use std::collections::BTreeMap;
use std::time::SystemTime;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The input of `sandbox_lease`. A request with only `image` is complete; everything else has a default. The
/// tenant comes from the server's `--tenant` flag.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LeaseInput {
    /// Optional. Leave it out: the server's `--tenant` flag sets the tenant. A value is accepted only when it
    /// equals that tenant, so a client written for the old contract keeps working.
    pub tenant: Option<String>,
    /// What to boot, as an OCI image reference such as `python:3-slim` or `ghcr.io/team/app:1.0`. Required unless
    /// `spec.image` names a non-registry image (a snapshot). The broker tries providers that boot containers first; set
    /// `required_capabilities.image_kind` to `wasm_component` for a Wasm component, or to `provider_image` for a
    /// provider's own template or a program on the worker's host.
    pub image: Option<String>,
    /// Providers to try, most preferred first: `local_docker`, `subprocess`, `k8s_micro_vm`, `docker_sandboxes`,
    /// `daytona`, `modal`, `hyperlight`, `v8_wasm`, `darwin_vm`, `kubevirt`, `azure_container_apps`, `substrate`,
    /// `firecracker`, `proxmox`, `fly`, `e2b`, `vercel`, `space`, `agent37`, `instabox`, `celesto`, `virtax`,
    /// `wasmcloud`, `wasmkernel` or `mock`. Request `virtax` alone with the configured image; `celesto` and
    /// `wasmkernel` are served only as the sole provider. Virtax networking defaults to `deny_all`; `allow_all`
    /// requires a network profile approved for this tenant in `native.virtax.profile`. Omitted providers default to
    /// live workers in broker order, excluding `virtax` and `wasmkernel`, and including `celesto` only when no other
    /// default is available. A broker that does not enforce its worker registry passes over a listed provider whose
    /// live workers are known unable to run the lease (lifetime, capacity, inferred requirements) and falls back to the
    /// first listed only when none fits; an enforced registry tries providers with a likely worker first. Name the
    /// provider when an image needs a particular one.
    pub provider_pref: Option<Vec<String>>,
    /// How long the lease lives, in wall-clock seconds. Default 600.
    pub ttl_seconds: Option<u32>,
    /// CPU-time budget in seconds. Default 300.
    pub cpu_seconds: Option<u32>,
    /// Memory limit in MiB. Default 512.
    pub memory_mib: Option<u32>,
    /// Environment variables for the sandbox.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Caller-defined metadata, at most five entries. `sandbox_list_leases` and `sandbox_reap_leases` filter by it.
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    /// A stable name to reconnect to the lease by later.
    pub name: Option<String>,
    /// Whether a named lease resumes from and captures to a snapshot derived from its name. Default true.
    pub persistent: Option<bool>,
    /// Set this whenever the call may be retried (a timeout, a dropped connection): the same key returns the
    /// same lease instead of creating a second one that leaks. Letters, digits, `-` and `_`, at most 256.
    /// Left out, every call gets a fresh key and so a retry can create another lease. Reusing the key of a
    /// lease that was cancelled returns that ended lease (#2899), so use a new key for a new lease.
    pub idempotency_key: Option<String>,
    /// Further `SandboxSpec` fields as a JSON object, merged over the defaults: `workspace` (default
    /// `{"empty":{}}`), `network_policy`, `platform`, `working_dir`, `user`, `mounts`, `exposed_ports` and the rest of
    /// `trogon_sandbox_contract::SandboxSpec`. Name `image`, `cpu_seconds`, `memory_mib` and `env` at the top level
    /// or here, not both.
    pub spec: Option<Map<String, Value>>,
    /// The preferred region, in the vendor's own naming.
    pub region: Option<String>,
    /// Regions to try, in order, when no worker can serve `region`.
    pub fallback_regions: Option<Vec<String>>,
    /// A `trogon_sandbox_contract::IsolationTier` such as `micro_vm`.
    pub isolation_tier: Option<Value>,
    /// A list of `trogon_sandbox_contract::HostImport`.
    pub host_imports: Option<Value>,
    /// A `trogon_sandbox_contract::CapabilityRequirements` object.
    pub required_capabilities: Option<Value>,
    /// Vendor options keyed by provider token, forwarded only to the worker of the provider that serves the lease.
    pub native: Option<Value>,
    /// Opts the create into a durable operation the broker records and re-drives.
    pub operation_id: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct LeaseIdInput {
    pub lease_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct WaitReleasedInput {
    pub lease_id: String,
    pub timeout_seconds: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct ListCapabilitiesInput {
    pub provider: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct ListLeasesInput {
    pub status_filter: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
    /// Keep only leases whose tags contain every entry.
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct ReapLeasesInput {
    /// Release only leases whose tags contain every entry.
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    /// Release only leases created at least this many seconds ago.
    pub older_than_seconds: Option<u32>,
    /// Release only leases with no activity for at least this many seconds.
    pub idle_for_seconds: Option<u32>,
    /// Report what would be released without releasing anything.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct SubscribeEvidenceOutput {
    pub subscribed: bool,
    pub lease_id: String,
    pub evidence_subject: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct EvidenceNotification {
    pub lease_id: String,
    pub subject_suffix: String,
    pub payload_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct ExtendTimeoutInput {
    pub lease_id: String,
    pub additional_seconds: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct ExtendTimeoutOutput {
    pub new_deadline: SystemTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct LimitsInput {}
