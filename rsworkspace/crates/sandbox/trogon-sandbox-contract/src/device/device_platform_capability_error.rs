use crate::{DeviceModel, DeviceRuntime};

/// A platform's advertised device lists exceed their wire bounds.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum DevicePlatformCapabilityError {
    #[error("device platform advertises more than {max} runtimes")]
    TooManyRuntimes { max: usize },
    #[error("device platform advertises more than {max} models")]
    TooManyModels { max: usize },
    #[error("device platform advertises runtime {0:?} more than once")]
    DuplicateRuntime(DeviceRuntime),
    #[error("device platform advertises model {0:?} more than once")]
    DuplicateModel(DeviceModel),
}
