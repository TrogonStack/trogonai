use serde::{Deserialize, Serialize};

use crate::{DeviceModel, DevicePlatform, DeviceRuntime};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DevicePlatformCapabilityWire {
    pub(crate) platform: DevicePlatform,
    pub(crate) runtimes: Vec<DeviceRuntime>,
    pub(crate) models: Vec<DeviceModel>,
}
