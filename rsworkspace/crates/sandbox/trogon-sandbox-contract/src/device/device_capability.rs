use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::device::device_capability_wire::DeviceCapabilityWire;
use crate::{CapabilitySupport, DeviceCapabilityError, DevicePlatformCapability};

/// Device support a provider has proven at startup.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "DeviceCapabilityWire", into = "DeviceCapabilityWire")]
pub struct DeviceCapability {
    platforms: Vec<DevicePlatformCapability>,
    pub supports_screen_stream: CapabilitySupport,
    pub supports_recording: CapabilitySupport,
    pub supports_vendor_viewer: CapabilitySupport,
    pub max_concurrent_devices: u32,
}

impl Default for DeviceCapability {
    fn default() -> Self {
        Self {
            platforms: Vec::new(),
            supports_screen_stream: CapabilitySupport::Unsupported,
            supports_recording: CapabilitySupport::Unsupported,
            supports_vendor_viewer: CapabilitySupport::Unsupported,
            max_concurrent_devices: 0,
        }
    }
}

impl DeviceCapability {
    pub fn new(
        platforms: Vec<DevicePlatformCapability>,
        supports_screen_stream: CapabilitySupport,
        supports_recording: CapabilitySupport,
        supports_vendor_viewer: CapabilitySupport,
        max_concurrent_devices: u32,
    ) -> Result<Self, DeviceCapabilityError> {
        let mut seen = HashSet::new();
        for platform in &platforms {
            if !seen.insert(platform.platform()) {
                return Err(DeviceCapabilityError::DuplicatePlatform(platform.platform()));
            }
        }
        Ok(Self {
            platforms,
            supports_screen_stream,
            supports_recording,
            supports_vendor_viewer,
            max_concurrent_devices,
        })
    }

    pub fn platforms(&self) -> &[DevicePlatformCapability] {
        &self.platforms
    }

    pub fn is_supported(&self) -> bool {
        !self.platforms.is_empty() && self.max_concurrent_devices > 0
    }
}

impl TryFrom<DeviceCapabilityWire> for DeviceCapability {
    type Error = DeviceCapabilityError;

    fn try_from(wire: DeviceCapabilityWire) -> Result<Self, Self::Error> {
        Self::new(
            wire.platforms,
            wire.supports_screen_stream,
            wire.supports_recording,
            wire.supports_vendor_viewer,
            wire.max_concurrent_devices,
        )
    }
}

impl From<DeviceCapability> for DeviceCapabilityWire {
    fn from(capability: DeviceCapability) -> Self {
        Self {
            platforms: capability.platforms,
            supports_screen_stream: capability.supports_screen_stream,
            supports_recording: capability.supports_recording,
            supports_vendor_viewer: capability.supports_vendor_viewer,
            max_concurrent_devices: capability.max_concurrent_devices,
        }
    }
}
