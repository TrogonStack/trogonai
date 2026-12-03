use serde::{Deserialize, Serialize};

use crate::{ConnectorKey, ConnectorKeyError, constants::EXTERNAL_CHANNEL_MAX};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ExternalChannel(String);

#[derive(Debug, thiserror::Error)]
pub enum ExternalChannelError {
    #[error("external source channel requires its connector key prefix")]
    Namespace,
    #[error("invalid external source channel connector key")]
    Key(#[from] ConnectorKeyError),
    #[error("external source channel must be an exact channel identifier")]
    Identifier,
    #[error("external source channel exceeds 300 characters")]
    Length,
}

impl ExternalChannel {
    pub fn new(key: &ConnectorKey, value: String) -> Result<Self, ExternalChannelError> {
        let channel = Self::try_from(value)?;
        if channel.key() != key.as_str() {
            return Err(ExternalChannelError::Namespace);
        }
        Ok(channel)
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

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.encode_utf16().count() > EXTERNAL_CHANNEL_MAX {
            return Err(ExternalChannelError::Length);
        }
        let (key, identifier) = value.split_once(':').ok_or(ExternalChannelError::Namespace)?;
        ConnectorKey::try_from(key.to_owned())?;
        if identifier.is_empty()
            || identifier.chars().any(|character| {
                character.is_control()
                    || character.is_whitespace()
                    || matches!(character, ':' | '*' | '?' | '[' | ']' | '{' | '}')
            })
            || identifier.split('/').any(|segment| matches!(segment, "" | "." | ".."))
        {
            return Err(ExternalChannelError::Identifier);
        }
        Ok(Self(value))
    }
}

impl std::borrow::Borrow<str> for ExternalChannel {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl From<ExternalChannel> for String {
    fn from(value: ExternalChannel) -> Self {
        value.0
    }
}
