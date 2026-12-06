use std::{path::Path, str::FromStr};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;

#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(try_from = "String")]
pub struct RepositoryRemote(String);

#[derive(Debug, thiserror::Error)]
#[error("repository remote must be a credential-free HTTPS or SSH URL, or an absolute local repository path")]
pub struct RepositoryRemoteError;

impl RepositoryRemote {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn template_key(&self) -> String {
        hex::encode(Sha256::digest(self.0.as_bytes()))
    }
}

impl FromStr for RepositoryRemote {
    type Err = RepositoryRemoteError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.to_owned().try_into()
    }
}

impl TryFrom<String> for RepositoryRemote {
    type Error = RepositoryRemoteError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.chars().any(char::is_control) {
            return Err(RepositoryRemoteError);
        }
        if Path::new(&value).is_absolute() {
            return Ok(Self(value));
        }
        let url = Url::parse(&value).map_err(|_| RepositoryRemoteError)?;
        if !matches!(url.scheme(), "https" | "ssh")
            || url.host().is_none()
            || url.path().trim_matches('/').is_empty()
            || url.password().is_some()
            || (url.scheme() == "https" && !url.username().is_empty())
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(RepositoryRemoteError);
        }
        Ok(Self(url.into()))
    }
}
