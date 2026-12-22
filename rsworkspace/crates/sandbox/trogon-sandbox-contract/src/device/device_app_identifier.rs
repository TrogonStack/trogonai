use crate::DeviceAppIdentifierError;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// A platform application identifier such as a bundle id or package name.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceAppIdentifier(String);

impl DeviceAppIdentifier {
    pub const MAX_LEN: usize = 128;

    pub fn new(value: impl Into<String>) -> Result<Self, DeviceAppIdentifierError> {
        let value = value.into();
        if value.is_empty() || value.len() > Self::MAX_LEN {
            return Err(DeviceAppIdentifierError::InvalidLength { max: Self::MAX_LEN });
        }
        if !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return Err(DeviceAppIdentifierError::InvalidCharacters);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceAppIdentifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DeviceAppIdentifier").field(&self.0).finish()
    }
}

impl TryFrom<String> for DeviceAppIdentifier {
    type Error = DeviceAppIdentifierError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for DeviceAppIdentifier {
    type Err = DeviceAppIdentifierError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl From<DeviceAppIdentifier> for String {
    fn from(value: DeviceAppIdentifier) -> Self {
        value.0
    }
}

impl fmt::Display for DeviceAppIdentifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
