use crate::{DeviceAccessibilityText, DeviceElementReference};
use serde::{Deserialize, Serialize};

/// The minimal normalized accessibility node returned by a snapshot.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceAccessibilityNode {
    pub reference: DeviceElementReference,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<DeviceAccessibilityText>,
}
