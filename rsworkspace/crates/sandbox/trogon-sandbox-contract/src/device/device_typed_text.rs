use crate::DeviceTypedTextError;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// Text sent to the device. Its debug output is always redacted.
#[derive(Clone, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceTypedText(String);

impl DeviceTypedText {
    pub const MAX_BYTES: usize = 64 * 1024;

    pub fn new(value: impl Into<String>) -> Result<Self, DeviceTypedTextError> {
        let value = value.into();
        if value.len() > Self::MAX_BYTES {
            Err(DeviceTypedTextError::TooLarge { max: Self::MAX_BYTES })
        } else {
            Ok(Self(value))
        }
    }

    pub fn expose_text(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceTypedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceTypedText([REDACTED])")
    }
}

impl TryFrom<String> for DeviceTypedText {
    type Error = DeviceTypedTextError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for DeviceTypedText {
    type Err = DeviceTypedTextError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl From<DeviceTypedText> for String {
    fn from(value: DeviceTypedText) -> Self {
        value.0
    }
}
