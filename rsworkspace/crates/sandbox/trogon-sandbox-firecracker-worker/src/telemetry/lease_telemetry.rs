use std::fmt;
use std::str::FromStr;

/// Which per-lease resource signals the worker exports on its metrics endpoint.
///
/// Every signal is read on the host from the lease's jailer cgroup and VMM threads, so
/// nothing in the guest can switch it off or feed it values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LeaseTelemetry {
    /// No per-lease signals.
    #[default]
    Off,
    /// CPU usage, CPU throttling, and CPU and memory pressure from each lease's cgroup.
    Cgroup,
    /// The cgroup signals plus hardware counters (cycles, instructions, last-level cache
    /// references and misses) on each lease's vCPU threads.
    Hardware,
}

impl LeaseTelemetry {
    pub fn reads_cgroups(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn reads_hardware_counters(self) -> bool {
        matches!(self, Self::Hardware)
    }
}

/// The text named no [`LeaseTelemetry`] variant.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown lease telemetry {0:?}: expected off, cgroup or hardware")]
pub struct LeaseTelemetryError(String);

impl FromStr for LeaseTelemetry {
    type Err = LeaseTelemetryError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "off" => Ok(Self::Off),
            "cgroup" => Ok(Self::Cgroup),
            "hardware" => Ok(Self::Hardware),
            other => Err(LeaseTelemetryError(other.to_owned())),
        }
    }
}

impl fmt::Display for LeaseTelemetry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::Cgroup => "cgroup",
            Self::Hardware => "hardware",
        })
    }
}

#[cfg(test)]
mod tests;
