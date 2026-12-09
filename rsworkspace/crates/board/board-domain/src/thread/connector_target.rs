use serde::{Deserialize, Serialize};

use crate::{ConnectorKey, thread::ThreadError};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ConnectorTarget(String);

impl ConnectorTarget {
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn key(&self) -> &str {
        self.0.split_once(':').map_or("", |(key, _)| key)
    }
}

impl TryFrom<String> for ConnectorTarget {
    type Error = ThreadError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        let (key, rest) = value.split_once(':').ok_or(ThreadError::Invalid("connector target"))?;
        if !(3..=300).contains(&value.encode_utf16().count())
            || rest.is_empty()
            || value.contains('\0')
            || ConnectorKey::try_from(key.to_owned()).is_err()
        {
            return Err(ThreadError::Invalid("connector target"));
        }
        Ok(Self(value))
    }
}

impl From<ConnectorTarget> for String {
    fn from(value: ConnectorTarget) -> Self {
        value.0
    }
}
