use crate::DeviceModelError;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// A normalized device model name.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceModel(String);

impl DeviceModel {
    pub const MAX_LEN: usize = 128;

    pub fn new(value: impl Into<String>) -> Result<Self, DeviceModelError> {
        let value = value.into();
        if value.is_empty() || value.len() > Self::MAX_LEN {
            Err(DeviceModelError::InvalidLength { max: Self::MAX_LEN })
        } else {
            Ok(Self(value))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DeviceModel").field(&self.0).finish()
    }
}

impl TryFrom<String> for DeviceModel {
    type Error = DeviceModelError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for DeviceModel {
    type Err = DeviceModelError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl From<DeviceModel> for String {
    fn from(value: DeviceModel) -> Self {
        value.0
    }
}

impl fmt::Display for DeviceModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
