use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::git_reference::valid_ref_name;

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct BranchName(String);

#[derive(Debug, thiserror::Error)]
#[error("branch must be a valid short Git branch name")]
pub struct BranchNameError;

impl BranchName {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for BranchName {
    type Err = BranchNameError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.to_owned().try_into()
    }
}

impl TryFrom<String> for BranchName {
    type Error = BranchNameError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value == "HEAD" || value.starts_with("refs/") || !valid_ref_name(&value) {
            return Err(BranchNameError);
        }
        Ok(Self(value))
    }
}

impl From<BranchName> for String {
    fn from(value: BranchName) -> Self {
        value.0
    }
}

impl fmt::Display for BranchName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
