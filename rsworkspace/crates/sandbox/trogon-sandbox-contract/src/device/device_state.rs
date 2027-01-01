use serde::{Deserialize, Serialize};

/// The normalized lifecycle state reported by a device controller.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    Booting,
    Ready,
    Busy,
    Stopped,
    Failed,
}
