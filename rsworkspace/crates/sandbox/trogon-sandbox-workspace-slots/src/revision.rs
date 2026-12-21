use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::{Commit, git_reference::valid_ref_name};

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Revision(RevisionKind);

#[derive(Clone, Debug, Eq, PartialEq)]
enum RevisionKind {
    Commit(Commit),
    Reference(String),
}

#[derive(Debug, thiserror::Error)]
#[error("revision must be a full object ID, HEAD, a branch, or a full refs/ name")]
pub struct RevisionError;

impl Revision {
    pub(crate) fn commit(&self) -> Option<&Commit> {
        match &self.0 {
            RevisionKind::Commit(commit) => Some(commit),
            RevisionKind::Reference(_) => None,
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        match &self.0 {
            RevisionKind::Commit(commit) => commit.as_str(),
            RevisionKind::Reference(reference) => reference,
        }
    }
}

impl FromStr for Revision {
    type Err = RevisionError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.to_owned().try_into()
    }
}

impl From<Commit> for Revision {
    fn from(commit: Commit) -> Self {
        Self(RevisionKind::Commit(commit))
    }
}

impl TryFrom<String> for Revision {
    type Error = RevisionError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if let Ok(commit) = value.parse() {
            return Ok(Self(RevisionKind::Commit(commit)));
        }
        if !valid_ref_name(&value) {
            return Err(RevisionError);
        }
        let reference = if value == "HEAD" || value.starts_with("refs/") {
            value
        } else {
            format!("refs/heads/{value}")
        };
        Ok(Self(RevisionKind::Reference(reference)))
    }
}

impl From<Revision> for String {
    fn from(value: Revision) -> Self {
        match value.0 {
            RevisionKind::Commit(commit) => commit.into(),
            RevisionKind::Reference(reference) => reference,
        }
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_str().fmt(formatter)
    }
}
