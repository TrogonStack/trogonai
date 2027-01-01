use crate::DeviceElementReferenceError;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// A reference returned by the latest accessibility snapshot.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceElementReference(String);

impl DeviceElementReference {
    pub const MAX_LEN: usize = 128;

    pub fn new(value: impl Into<String>) -> Result<Self, DeviceElementReferenceError> {
        let value = value.into();
        if value.is_empty() || value.len() > Self::MAX_LEN {
            return Err(DeviceElementReferenceError::InvalidLength { max: Self::MAX_LEN });
        }
        if !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(DeviceElementReferenceError::InvalidCharacters);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceElementReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DeviceElementReference").field(&self.0).finish()
    }
}

impl TryFrom<String> for DeviceElementReference {
    type Error = DeviceElementReferenceError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for DeviceElementReference {
    type Err = DeviceElementReferenceError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl From<DeviceElementReference> for String {
    fn from(value: DeviceElementReference) -> Self {
        value.0
    }
}

impl fmt::Display for DeviceElementReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
