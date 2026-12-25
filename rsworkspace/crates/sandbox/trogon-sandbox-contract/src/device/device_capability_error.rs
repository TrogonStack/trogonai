use crate::DevicePlatform;

/// A device capability profile is outside its wire bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceCapabilityError {
    #[error("device capability advertises platform {0:?} more than once")]
    DuplicatePlatform(DevicePlatform),
}
