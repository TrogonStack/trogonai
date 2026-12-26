use serde::{Deserialize, Serialize};

/// The encoding of a screenshot.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceImageFormat {
    Png,
    Jpeg,
}
