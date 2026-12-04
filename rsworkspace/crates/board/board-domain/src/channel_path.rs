use crate::board_error::BoardError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ChannelPath(String);

impl ChannelPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ChannelPath {
    type Error = BoardError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.contains('*')
            || value.chars().any(char::is_control)
            || value
                .split('/')
                .any(|s| s.trim().is_empty() || s.trim() != s || matches!(s, "." | ".."))
        {
            return Err(BoardError::InvalidChannel);
        }
        Ok(Self(value))
    }
}

impl From<ChannelPath> for String {
    fn from(path: ChannelPath) -> Self {
        path.0
    }
}

impl std::str::FromStr for ChannelPath {
    type Err = BoardError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.to_owned().try_into()
    }
}
