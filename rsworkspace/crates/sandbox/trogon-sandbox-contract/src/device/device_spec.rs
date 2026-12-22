use serde::{Deserialize, Serialize};

use crate::{DeviceAppSource, DeviceModel, DevicePlatform, DeviceRuntime};

/// The device a lease holds for its lifetime.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceSpec {
    pub platform: DevicePlatform,
    pub model: DeviceModel,
    pub runtime: DeviceRuntime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_source: Option<DeviceAppSource>,
}
