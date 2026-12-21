use serde::{Deserialize, Serialize};

/// Administrative resource values, converted into validated limits during policy compilation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsInput {
    pub command_seconds: u32,
    pub memory_mib: u32,
    pub processes: u32,
    pub payload_bytes: u32,
    pub model_calls: u32,
    pub tool_calls: u32,
}
