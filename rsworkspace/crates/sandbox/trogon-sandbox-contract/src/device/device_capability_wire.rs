use serde::{Deserialize, Serialize};

use crate::{CapabilitySupport, DevicePlatformCapability};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DeviceCapabilityWire {
    pub(crate) platforms: Vec<DevicePlatformCapability>,
    pub(crate) supports_screen_stream: CapabilitySupport,
    pub(crate) supports_recording: CapabilitySupport,
    pub(crate) supports_vendor_viewer: CapabilitySupport,
    pub(crate) max_concurrent_devices: u32,
}
