use std::time::Duration;

use crate::PublishTarget;
use crate::constants;

/// What the provider needs to place a lease's workload on the host.
#[derive(Debug, Clone)]
pub struct WasmcloudConfig {
    /// The host namespace every workload of this worker lives in. The worker owns it: startup
    /// reconciliation deletes the annotated workloads in it that no attempt claims.
    pub namespace: String,
    pub publish: PublishTarget,
    pub guest_registries: crate::GuestRegistryPolicy,
    /// Base URL of the ingress the runner is reached through.
    pub ingress_url: String,
    /// The ingress domain workload hosts are labels of.
    pub ingress_domain: String,
    /// Marks workloads so Desktop runs the images this worker publishes without signatures.
    pub allow_unsigned: bool,
    /// How many leases the worker holds at once, counting the ones it has not finished cleaning up.
    pub max_concurrent_leases: u32,
    pub start_timeout: Duration,
    pub poll_interval: Duration,
    pub reclaim_timeout: Duration,
    pub apply_settle_window: Duration,
    /// Durable state stored alongside the dispatch ledger.
    pub attempt_files: Option<std::path::PathBuf>,
}

impl WasmcloudConfig {
    pub fn new(
        namespace: impl Into<String>,
        publish: PublishTarget,
        ingress_url: impl Into<String>,
        ingress_domain: impl Into<String>,
        allow_unsigned: bool,
        max_concurrent_leases: u32,
    ) -> Self {
        Self {
            namespace: namespace.into(),
            guest_registries: crate::GuestRegistryPolicy::new(publish.registry(), &[]),
            publish,
            ingress_url: ingress_url.into(),
            ingress_domain: ingress_domain.into(),
            allow_unsigned,
            max_concurrent_leases,
            start_timeout: constants::DEFAULT_START_TIMEOUT,
            poll_interval: constants::DEFAULT_POLL_INTERVAL,
            reclaim_timeout: constants::DEFAULT_RECLAIM_TIMEOUT,
            apply_settle_window: Duration::from_secs(2),
            attempt_files: None,
        }
    }
}
