//! Observability owned by the worker.
//!
//! Per-lease resource signals are read on the host, from the lease's jailer cgroup and the
//! VMM's vCPU threads, so a guest can neither disable nor forge them. They are exported on
//! the worker's metrics endpoint; nothing here acts on them.

mod cgroup_usage;
pub mod lease_telemetry;
pub mod lease_usage_collector;
#[cfg(target_os = "linux")]
mod vcpu_counters;

pub use lease_telemetry::{LeaseTelemetry, LeaseTelemetryError};
pub use lease_usage_collector::{LeaseUsageCollector, LeaseUsageError};
