use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Commit(String);

#[derive(Debug, thiserror::Error)]
#[error("commit must be a full SHA-1 or SHA-256 hexadecimal object ID")]
pub struct CommitError;

impl Commit {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn object_format(&self) -> &'static str {
        if self.0.len() == 40 { "sha1" } else { "sha256" }
    }
}

impl FromStr for Commit {
    type Err = CommitError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.to_owned().try_into()
    }
}

impl TryFrom<String> for Commit {
    type Error = CommitError;

    fn try_from(mut value: String) -> Result<Self, Self::Error> {
        if !matches!(value.len(), 40 | 64) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CommitError);
        }
        value.make_ascii_lowercase();
        Ok(Self(value))
    }
}

impl From<Commit> for String {
    fn from(value: Commit) -> Self {
        value.0
    }
}

impl fmt::Display for Commit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
