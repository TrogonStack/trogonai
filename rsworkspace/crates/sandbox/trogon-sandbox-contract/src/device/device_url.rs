use crate::DeviceUrlError;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// A URL opened by the device controller.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceUrl(String);

impl DeviceUrl {
    pub const MAX_LEN: usize = 2048;

    pub fn new(value: impl Into<String>) -> Result<Self, DeviceUrlError> {
        let value = value.into();
        if value.is_empty() || value.len() > Self::MAX_LEN {
            return Err(DeviceUrlError::InvalidLength { max: Self::MAX_LEN });
        }
        url::Url::parse(&value).map_err(|_| DeviceUrlError::InvalidUrl)?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DeviceUrl").field(&self.0).finish()
    }
}

impl TryFrom<String> for DeviceUrl {
    type Error = DeviceUrlError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for DeviceUrl {
    type Err = DeviceUrlError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl From<DeviceUrl> for String {
    fn from(value: DeviceUrl) -> Self {
        value.0
    }
}

impl fmt::Display for DeviceUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
