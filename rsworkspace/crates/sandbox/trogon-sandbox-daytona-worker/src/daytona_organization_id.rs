use std::str::FromStr;

use crate::DaytonaOrganizationIdError;

/// The organization the configured Daytona v2 project key must belong to.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct DaytonaOrganizationId(String);

impl DaytonaOrganizationId {
    pub fn new(id: &str) -> Result<Self, DaytonaOrganizationIdError> {
        if id.is_empty() {
            return Err(DaytonaOrganizationIdError::Empty);
        }
        if !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(DaytonaOrganizationIdError::Invalid);
        }
        Ok(Self(id.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for DaytonaOrganizationId {
    type Err = DaytonaOrganizationIdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}
