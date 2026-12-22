use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::device::device_platform_capability_wire::DevicePlatformCapabilityWire;
use crate::{DeviceModel, DevicePlatform, DevicePlatformCapabilityError, DeviceRuntime};

/// Device runtimes and models offered for one platform.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "DevicePlatformCapabilityWire", into = "DevicePlatformCapabilityWire")]
pub struct DevicePlatformCapability {
    platform: DevicePlatform,
    runtimes: Vec<DeviceRuntime>,
    models: Vec<DeviceModel>,
}

impl DevicePlatformCapability {
    pub const MAX_RUNTIMES: usize = 16;
    pub const MAX_MODELS: usize = 64;

    pub fn new(
        platform: DevicePlatform,
        runtimes: Vec<DeviceRuntime>,
        models: Vec<DeviceModel>,
    ) -> Result<Self, DevicePlatformCapabilityError> {
        if runtimes.len() > Self::MAX_RUNTIMES {
            return Err(DevicePlatformCapabilityError::TooManyRuntimes {
                max: Self::MAX_RUNTIMES,
            });
        }
        if models.len() > Self::MAX_MODELS {
            return Err(DevicePlatformCapabilityError::TooManyModels { max: Self::MAX_MODELS });
        }
        let mut seen_runtimes = HashSet::new();
        for runtime in &runtimes {
            if !seen_runtimes.insert(runtime) {
                return Err(DevicePlatformCapabilityError::DuplicateRuntime(runtime.clone()));
            }
        }
        let mut seen_models = HashSet::new();
        for model in &models {
            if !seen_models.insert(model) {
                return Err(DevicePlatformCapabilityError::DuplicateModel(model.clone()));
            }
        }
        Ok(Self {
            platform,
            runtimes,
            models,
        })
    }

    pub fn platform(&self) -> DevicePlatform {
        self.platform
    }

    pub fn runtimes(&self) -> &[DeviceRuntime] {
        &self.runtimes
    }

    pub fn models(&self) -> &[DeviceModel] {
        &self.models
    }
}

impl TryFrom<DevicePlatformCapabilityWire> for DevicePlatformCapability {
    type Error = DevicePlatformCapabilityError;

    fn try_from(wire: DevicePlatformCapabilityWire) -> Result<Self, Self::Error> {
        Self::new(wire.platform, wire.runtimes, wire.models)
    }
}

impl From<DevicePlatformCapability> for DevicePlatformCapabilityWire {
    fn from(capability: DevicePlatformCapability) -> Self {
        Self {
            platform: capability.platform,
            runtimes: capability.runtimes,
            models: capability.models,
        }
    }
}
