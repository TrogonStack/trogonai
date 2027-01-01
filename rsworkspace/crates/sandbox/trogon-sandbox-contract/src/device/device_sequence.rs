use crate::DeviceSequenceError;
use serde::{Deserialize, Serialize};

/// The ordered sequence of a mutating operation within a control term.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct DeviceSequence(u64);

impl DeviceSequence {
    pub const MAX: u64 = 9_007_199_254_740_991;

    pub fn new(value: u64) -> Result<Self, DeviceSequenceError> {
        if value <= Self::MAX {
            Ok(Self(value))
        } else {
            Err(DeviceSequenceError::OutOfRange { max: Self::MAX })
        }
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

impl TryFrom<u64> for DeviceSequence {
    type Error = DeviceSequenceError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<DeviceSequence> for u64 {
    fn from(value: DeviceSequence) -> Self {
        value.0
    }
}
