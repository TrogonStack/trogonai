use serde::{Deserialize, Serialize};

use crate::ConnectorKey;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ExternalChannel(String);

#[derive(Debug, thiserror::Error)]
#[error("invalid external source channel")]
pub struct ExternalChannelError;

impl ExternalChannel {
    pub fn new(_key: &ConnectorKey, _value: String) -> Result<Self, ExternalChannelError> {
        Err(ExternalChannelError)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn key(&self) -> &str {
        self.0.split_once(':').map_or("", |(key, _)| key)
    }
}

impl TryFrom<String> for ExternalChannel {
    type Error = ExternalChannelError;

    fn try_from(_value: String) -> Result<Self, Self::Error> {
        Err(ExternalChannelError)
    }
}

impl From<ExternalChannel> for String {
    fn from(value: ExternalChannel) -> Self {
        value.0
    }
}
