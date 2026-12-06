use serde::{Deserialize, Serialize};

use crate::{CapabilitySupport, ResourceRange};

/// Machine-size ranges a worker can honour.
///
/// `None` means the worker cannot enforce that resource at all, so a request carrying it must be
/// refused instead of running on an unsized machine.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResourceCapability {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vcpu_millis: Option<ResourceRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mib: Option<ResourceRange>,
    /// Enforces the cumulative lease CPU budget across the whole running guest, including detached work.
    #[serde(default, skip_serializing_if = "CapabilitySupport::is_unsupported")]
    pub enforces_cpu_time_limit: CapabilitySupport,
    /// Live CPU and memory readings are available for a running lease.
    #[serde(default)]
    pub reports_usage_gauges: CapabilitySupport,
}
