use crate::DeviceDurationError;
use serde::{Deserialize, Serialize};

/// A gesture duration in milliseconds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct DeviceDuration(u32);

impl DeviceDuration {
    pub const MIN_MILLIS: u32 = 1;
    pub const MAX_MILLIS: u32 = 5 * 60 * 1000;

    pub fn new(value: u32) -> Result<Self, DeviceDurationError> {
        if (Self::MIN_MILLIS..=Self::MAX_MILLIS).contains(&value) {
            Ok(Self(value))
        } else {
            Err(DeviceDurationError::OutOfRange {
                min: Self::MIN_MILLIS,
                max: Self::MAX_MILLIS,
            })
        }
    }

    pub fn millis(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for DeviceDuration {
    type Error = DeviceDurationError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<DeviceDuration> for u32 {
    fn from(value: DeviceDuration) -> Self {
        value.0
    }
}
