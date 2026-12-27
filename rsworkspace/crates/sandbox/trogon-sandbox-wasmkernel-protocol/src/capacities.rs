use serde::{Deserialize, Serialize};

use crate::{OutputLimit, TimeLimit};

/// What the operator allows each request, so the worker can refuse a larger one itself.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capacities {
    pub cpus: u32,
    pub memory_mib: u64,
    /// Runs, file operations and saves at once.
    pub max_running_per_sandbox: u32,
    pub max_time_limit_ms: TimeLimit,
    /// For each output stream of a run.
    pub max_output_bytes: OutputLimit,
    /// For a file, and for a run's stdin.
    pub max_file_bytes: u64,
}
