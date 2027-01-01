use crate::{Base64Data, DeviceScreenshotError};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// A base64 encoded screenshot, capped before it reaches the wire. Its debug output is always redacted.
#[derive(Clone, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceScreenshot(Base64Data);

impl DeviceScreenshot {
    pub const MAX_BYTES: usize = 5 * 1024 * 1024;

    pub fn new(value: impl Into<String>) -> Result<Self, DeviceScreenshotError> {
        let value = value.into();
        if value.is_empty() {
            return Err(DeviceScreenshotError::Empty);
        }
        if value.len() > Self::MAX_BYTES.div_ceil(3) * 4 {
            return Err(DeviceScreenshotError::TooLarge { max: Self::MAX_BYTES });
        }
        let data = Base64Data::new(value).map_err(DeviceScreenshotError::InvalidBase64)?;
        let padding = data.as_str().bytes().rev().take_while(|byte| *byte == b'=').count();
        if data.as_str().len() / 4 * 3 - padding > Self::MAX_BYTES {
            return Err(DeviceScreenshotError::TooLarge { max: Self::MAX_BYTES });
        }
        Ok(Self(data))
    }

    pub fn expose_base64(&self) -> &Base64Data {
        &self.0
    }
}

impl fmt::Debug for DeviceScreenshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceScreenshot([REDACTED])")
    }
}

impl TryFrom<String> for DeviceScreenshot {
    type Error = DeviceScreenshotError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for DeviceScreenshot {
    type Err = DeviceScreenshotError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl From<DeviceScreenshot> for String {
    fn from(value: DeviceScreenshot) -> Self {
        value.0.into()
    }
}
