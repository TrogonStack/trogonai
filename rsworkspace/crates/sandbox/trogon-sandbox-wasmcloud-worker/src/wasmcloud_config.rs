use std::time::Duration;

use crate::PublishTarget;

/// How long a workload may take to reach `running` before the lease fails.
pub const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(60);

/// How often a workload's state is polled while waiting on it.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long a delete may take to be confirmed before the workload is reported stuck.
pub const DEFAULT_RECLAIM_TIMEOUT: Duration = Duration::from_secs(30);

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
            start_timeout: DEFAULT_START_TIMEOUT,
            poll_interval: DEFAULT_POLL_INTERVAL,
            reclaim_timeout: DEFAULT_RECLAIM_TIMEOUT,
            apply_settle_window: Duration::from_secs(2),
            attempt_files: None,
        }
    }
}
