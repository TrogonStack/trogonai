use std::fmt;

use crate::MachineIdError;

/// An InstaBox machine identifier.
#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, serde::Deserialize)]
#[serde(try_from = "String")]
pub struct MachineId(String);

impl MachineId {
    pub fn new(value: impl Into<String>) -> Result<Self, MachineIdError> {
        let value = value.into();
        let well_formed = !matches!(value.as_str(), "" | "." | "..")
            && value.len() <= 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        if well_formed {
            Ok(Self(value))
        } else {
            Err(MachineIdError)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for MachineId {
    type Error = MachineIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl fmt::Display for MachineId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
