use serde::{Deserialize, Serialize};

use crate::constants::CONNECTOR_KEY_MAX;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ConnectorKey(String);

#[derive(Debug, thiserror::Error)]
#[error("invalid connector key")]
pub struct ConnectorKeyError;

impl ConnectorKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ConnectorKey {
    type Error = ConnectorKeyError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if !(1..=CONNECTOR_KEY_MAX).contains(&value.len())
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(ConnectorKeyError);
        }
        Ok(Self(value))
    }
}

impl From<ConnectorKey> for String {
    fn from(value: ConnectorKey) -> Self {
        value.0
    }
}
