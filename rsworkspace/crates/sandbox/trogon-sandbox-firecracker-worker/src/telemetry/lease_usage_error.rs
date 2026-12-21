/// Why lease telemetry could not be set up.
#[derive(Debug, thiserror::Error)]
pub enum LeaseUsageError {
    #[error("defining the lease telemetry metrics")]
    Metrics(#[source] prometheus::Error),
    #[error("hardware counters are unavailable on this host; use --lease-telemetry cgroup")]
    HardwareCountersUnavailable(#[source] std::io::Error),
    #[error("hardware counters are only supported on Linux")]
    HardwareCountersUnsupported,
    #[error(
        "hardware counters are only verified on x86_64 Intel, where the kernel's generic cache events count the \
         last-level cache; this host reports {vendor:?}; use --lease-telemetry cgroup"
    )]
    HardwareCountersUnverified { vendor: String },
}
