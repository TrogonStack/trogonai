use serde::{Deserialize, Serialize};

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

    fn try_from(_value: String) -> Result<Self, Self::Error> {
        Err(ConnectorKeyError)
    }
}

impl From<ConnectorKey> for String {
    fn from(value: ConnectorKey) -> Self {
        value.0
    }
}
