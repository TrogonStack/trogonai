use std::fmt;

use serde::{Deserialize, Serialize};

use crate::HoldIdError;
use crate::constants::MAX_HOLD_ID_BYTES;

/// Names one request an egress proxy holds while its decider makes up its mind.
///
/// It holds one to [`MAX_HOLD_ID_BYTES`] ASCII letters, digits, `_` or `-`, so it is always a single NATS subject
/// token, and serializes as a JSON string.
#[derive(Debug, Clone, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HoldId(String);

impl HoldId {
    pub fn new(value: impl Into<String>) -> Result<Self, HoldIdError> {
        let value = value.into();
        if value.is_empty() {
            return Err(HoldIdError::Empty);
        }
        if value.len() > MAX_HOLD_ID_BYTES {
            return Err(HoldIdError::TooLong { max: MAX_HOLD_ID_BYTES });
        }
        if !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(HoldIdError::InvalidCharacter);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for HoldId {
    type Error = HoldIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<HoldId> for String {
    fn from(id: HoldId) -> Self {
        id.0
    }
}

impl fmt::Display for HoldId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}
