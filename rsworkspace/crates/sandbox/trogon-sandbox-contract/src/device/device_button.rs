use serde::{Deserialize, Serialize};

/// A normalized device button.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceButton {
    Home,
    Back,
    AppSwitch,
    VolumeUp,
    VolumeDown,
    Power,
}
