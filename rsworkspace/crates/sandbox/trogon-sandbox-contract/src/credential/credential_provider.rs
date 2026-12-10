use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::CredentialProviderError;

/// The system a credential is issued for.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialProvider {
    Registry,
    S3,
    Daytona,
    Modal,
    Azure,
    Docker,
    Git,
    /// Session tokens for SSH access to a sandbox.
    Ssh,
    /// A generic API key the lease swaps in at allowed HTTPS hosts.
    ApiKey,
}

impl CredentialProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Registry => "registry",
            Self::S3 => "s3",
            Self::Daytona => "daytona",
            Self::Modal => "modal",
            Self::Azure => "azure",
            Self::Docker => "docker",
            Self::Git => "git",
            Self::Ssh => "ssh",
            Self::ApiKey => "api_key",
        }
    }
}

impl FromStr for CredentialProvider {
    type Err = CredentialProviderError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "registry" => Ok(Self::Registry),
            "s3" => Ok(Self::S3),
            "daytona" => Ok(Self::Daytona),
            "modal" => Ok(Self::Modal),
            "azure" => Ok(Self::Azure),
            "docker" => Ok(Self::Docker),
            "git" => Ok(Self::Git),
            "ssh" => Ok(Self::Ssh),
            "api_key" => Ok(Self::ApiKey),
            _ => Err(CredentialProviderError::Unknown),
        }
    }
}

impl fmt::Display for CredentialProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}
