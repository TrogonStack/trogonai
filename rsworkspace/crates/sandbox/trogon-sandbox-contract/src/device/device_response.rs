use crate::{
    DeviceAccessibilityNode, DeviceError, DeviceImageFormat, DeviceModel, DevicePlatform, DeviceRuntime,
    DeviceScreenSize, DeviceScreenshot, DeviceState, LeaseError,
};
use serde::{Deserialize, Serialize};

/// The reply to a device operation, tagged by `outcome`.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum DeviceResponse {
    Describe {
        platform: DevicePlatform,
        model: DeviceModel,
        runtime: DeviceRuntime,
        screen_size: DeviceScreenSize,
        state: DeviceState,
    },
    Snapshot {
        nodes: Vec<DeviceAccessibilityNode>,
    },
    Screenshot {
        format: DeviceImageFormat,
        image: DeviceScreenshot,
    },
    Done,
    Failed(DeviceError),
    Unsupported,
    Denied(LeaseError),
}
