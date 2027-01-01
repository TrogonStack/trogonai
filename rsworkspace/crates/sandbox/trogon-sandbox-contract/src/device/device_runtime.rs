use crate::DeviceRuntimeError;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// A normalized operating-system runtime version.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceRuntime(String);

impl DeviceRuntime {
    pub const MAX_LEN: usize = 128;

    pub fn new(value: impl Into<String>) -> Result<Self, DeviceRuntimeError> {
        let value = value.into();
        if value.is_empty() || value.len() > Self::MAX_LEN {
            Err(DeviceRuntimeError::InvalidLength { max: Self::MAX_LEN })
        } else {
            Ok(Self(value))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DeviceRuntime").field(&self.0).finish()
    }
}

impl TryFrom<String> for DeviceRuntime {
    type Error = DeviceRuntimeError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for DeviceRuntime {
    type Err = DeviceRuntimeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl From<DeviceRuntime> for String {
    fn from(value: DeviceRuntime) -> Self {
        value.0
    }
}

impl fmt::Display for DeviceRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
