use trogon_sandbox_contract::{ProviderCapabilityProfile, SandboxSpec};

use crate::device_unsupported_error::DeviceUnsupportedError;

/// Rejects a device spec until the worker has device capability support.
pub fn reject_unsupported_device(
    spec: &SandboxSpec,
    profile: &ProviderCapabilityProfile,
) -> Result<(), DeviceUnsupportedError> {
    if spec.device().is_some() {
        return Err(DeviceUnsupportedError::new(profile.provider));
    }
    Ok(())
}
