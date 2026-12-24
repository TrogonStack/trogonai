//! Observability owned by the worker.
//!
//! Per-lease resource signals are read on the host, from the lease's jailer cgroup and the
//! VMM's vCPU threads, so a guest can neither disable nor forge them.

pub(crate) mod cgroup_id;
pub(crate) mod cgroup_usage;
pub mod lease_signals;
pub mod lease_telemetry;
pub mod lease_usage_collector;
pub mod lease_usage_error;
#[cfg(target_os = "linux")]
mod vcpu_counters;
pub(crate) mod vcpu_counts;

pub use lease_signals::LeaseSignals;
pub use lease_telemetry::{LeaseTelemetry, LeaseTelemetryError};
pub use lease_usage_collector::LeaseUsageCollector;
pub use lease_usage_error::LeaseUsageError;
