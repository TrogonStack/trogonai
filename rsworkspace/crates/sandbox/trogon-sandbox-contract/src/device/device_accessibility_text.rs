use crate::DeviceAccessibilityTextError;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// Text returned by an accessibility snapshot. Its debug output is always redacted.
#[derive(Clone, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceAccessibilityText(String);

impl DeviceAccessibilityText {
    pub const MAX_BYTES: usize = 16 * 1024;

    pub fn new(value: impl Into<String>) -> Result<Self, DeviceAccessibilityTextError> {
        let value = value.into();
        if value.len() > Self::MAX_BYTES {
            Err(DeviceAccessibilityTextError::TooLarge { max: Self::MAX_BYTES })
        } else {
            Ok(Self(value))
        }
    }

    pub fn expose_text(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceAccessibilityText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceAccessibilityText([REDACTED])")
    }
}

impl TryFrom<String> for DeviceAccessibilityText {
    type Error = DeviceAccessibilityTextError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for DeviceAccessibilityText {
    type Err = DeviceAccessibilityTextError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl From<DeviceAccessibilityText> for String {
    fn from(value: DeviceAccessibilityText) -> Self {
        value.0
    }
}
