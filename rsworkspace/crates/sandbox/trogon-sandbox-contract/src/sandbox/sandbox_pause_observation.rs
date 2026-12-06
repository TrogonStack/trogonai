use serde::{Deserialize, Serialize};

/// Evidence from a read-only check of the requested native sandbox.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxPauseObservation {
    FullSnapshot,
    Running,
    Transitioning,
    Unconfirmed,
}
