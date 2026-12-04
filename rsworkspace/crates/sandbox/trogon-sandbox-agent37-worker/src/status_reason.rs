use serde::Deserialize;

/// Why Agent37 last moved an instance to its current status, as the instance object reports it.
#[derive(Debug, Clone, Deserialize)]
pub struct StatusReason {
    pub code: Option<String>,
}
