use std::io;
use std::path::Path;

/// One reading of a lease cgroup's CPU and pressure accounting. Every value is a
/// cumulative total in microseconds since the cgroup was created.
///
/// Pressure totals are absent when the kernel was built or booted without PSI.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CgroupUsage {
    pub(crate) cpu_usage_usec: u64,
    pub(crate) cpu_throttled_usec: u64,
    pub(crate) cpu_some_stalled_usec: Option<u64>,
    pub(crate) memory_some_stalled_usec: Option<u64>,
    pub(crate) memory_full_stalled_usec: Option<u64>,
}

impl CgroupUsage {
    /// Reads `cpu.stat`, `cpu.pressure` and `memory.pressure` from `cgroup`. Fails only when
    /// `cpu.stat` cannot be read, which is what happens once the cgroup has been removed.
    pub(crate) fn read(cgroup: &Path) -> io::Result<Self> {
        let cpu_stat = std::fs::read_to_string(cgroup.join("cpu.stat"))?;
        let cpu_pressure = std::fs::read_to_string(cgroup.join("cpu.pressure")).ok();
        let memory_pressure = std::fs::read_to_string(cgroup.join("memory.pressure")).ok();
        Ok(Self {
            cpu_usage_usec: stat_field(&cpu_stat, "usage_usec").unwrap_or(0),
            cpu_throttled_usec: stat_field(&cpu_stat, "throttled_usec").unwrap_or(0),
            cpu_some_stalled_usec: cpu_pressure
                .as_deref()
                .and_then(|text| pressure_total(text, Share::Some)),
            memory_some_stalled_usec: memory_pressure
                .as_deref()
                .and_then(|text| pressure_total(text, Share::Some)),
            memory_full_stalled_usec: memory_pressure
                .as_deref()
                .and_then(|text| pressure_total(text, Share::Full)),
        })
    }
}

/// Which PSI line: some tasks stalled, or all non-idle tasks stalled at once.
#[derive(Debug, Clone, Copy)]
enum Share {
    Some,
    Full,
}

/// A `key value` line of a flat-keyed cgroup file such as `cpu.stat`.
fn stat_field(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once(' ')?;
        (name == key).then(|| value.trim().parse().ok()).flatten()
    })
}

/// The `total=` field of a PSI line: `some avg10=0.00 avg60=0.00 avg300=0.00 total=1234`.
fn pressure_total(text: &str, share: Share) -> Option<u64> {
    let prefix = match share {
        Share::Some => "some ",
        Share::Full => "full ",
    };
    let line = text.lines().find(|line| line.starts_with(prefix))?;
    line.split_whitespace()
        .find_map(|field| field.strip_prefix("total="))
        .and_then(|total| total.parse().ok())
}

#[cfg(test)]
mod tests;
