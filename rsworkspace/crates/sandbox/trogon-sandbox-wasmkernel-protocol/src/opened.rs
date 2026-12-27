use serde::{Deserialize, Serialize};

/// Whether the sandbox started from the prepared base or from a saved one.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Opened {
    Fresh,
    Restored,
}
