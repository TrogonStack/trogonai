use crate::DeviceAppSourceError;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// A name or reference for an application source. It never contains application bytes.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceAppSource(String);

impl DeviceAppSource {
    pub const MAX_LEN: usize = 2048;

    pub fn new(value: impl Into<String>) -> Result<Self, DeviceAppSourceError> {
        let value = value.into();
        if value.is_empty() || value.len() > Self::MAX_LEN {
            Err(DeviceAppSourceError::InvalidLength { max: Self::MAX_LEN })
        } else {
            Ok(Self(value))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceAppSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DeviceAppSource").field(&self.0).finish()
    }
}

impl TryFrom<String> for DeviceAppSource {
    type Error = DeviceAppSourceError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for DeviceAppSource {
    type Err = DeviceAppSourceError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl From<DeviceAppSource> for String {
    fn from(value: DeviceAppSource) -> Self {
        value.0
    }
}

impl fmt::Display for DeviceAppSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
