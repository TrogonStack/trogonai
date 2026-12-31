use std::fmt;

use buffa::Message as _;
use buffa_types::google::protobuf::Struct;

use crate::constants::MAX_LAUNCH_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LaunchError {
    #[error("launch is longer than {MAX_LAUNCH_BYTES} encoded bytes")]
    TooLong,
}

/// T3 Code's own model, workspace and runtime settings, kept opaque so they can
/// change without a release of this service.
#[derive(Clone, PartialEq)]
pub struct LaunchSettings(Struct);

impl LaunchSettings {
    pub fn new(value: Struct) -> Result<Self, LaunchError> {
        if value.encode_to_vec().len() > MAX_LAUNCH_BYTES {
            return Err(LaunchError::TooLong);
        }
        Ok(Self(value))
    }

    pub fn to_proto(&self) -> Struct {
        self.0.clone()
    }
}

impl fmt::Debug for LaunchSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LaunchSettings(redacted)")
    }
}
