use trogon_sandbox_contract::{ProviderCapabilityProfile, SandboxSpec};

use crate::device_unsupported_error::DeviceUnsupportedError;

/// Rejects a device spec when the worker has no device capability support.
pub fn reject_unsupported_device(
    spec: &SandboxSpec,
    profile: &ProviderCapabilityProfile,
) -> Result<(), DeviceUnsupportedError> {
    if spec.device().is_some() && !profile.device.is_supported() {
        return Err(DeviceUnsupportedError::new(profile.provider));
    }
    Ok(())
}
