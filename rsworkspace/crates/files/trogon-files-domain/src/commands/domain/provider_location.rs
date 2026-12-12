use crate::constants::{DOWNLOAD_URL_MAX_LEN, HTTPS_SCHEME};
use trogonai_proto::files::types_v1alpha1 as types;

/// Provider metadata the fetcher may use to reach a file, such as a Slack
/// `url_private_download`. It is never authority: the grant's fixed ceiling
/// decides what may be fetched (ADR#0108, section 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderLocation(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderLocationError {
    #[error("download_url must be an https URL with a host")]
    NotHttps,
    #[error("download_url is longer than {DOWNLOAD_URL_MAX_LEN} characters")]
    TooLong,
    #[error("download_url cannot contain whitespace or control characters")]
    InvalidCharacter,
}

impl ProviderLocation {
    pub fn new(download_url: impl Into<String>) -> Result<Self, ProviderLocationError> {
        let download_url = download_url.into();
        if download_url.chars().count() > DOWNLOAD_URL_MAX_LEN {
            return Err(ProviderLocationError::TooLong);
        }
        if download_url.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(ProviderLocationError::InvalidCharacter);
        }
        let Some(rest) = download_url.strip_prefix(HTTPS_SCHEME) else {
            return Err(ProviderLocationError::NotHttps);
        };
        if rest.is_empty() || rest.starts_with('/') {
            return Err(ProviderLocationError::NotHttps);
        }
        Ok(Self(download_url))
    }

    pub fn download_url(&self) -> &str {
        &self.0
    }

    pub fn to_proto(&self) -> types::ProviderLocation {
        types::ProviderLocation {
            download_url: self.0.clone(),
        }
    }
}

impl TryFrom<&types::ProviderLocation> for ProviderLocation {
    type Error = ProviderLocationError;

    fn try_from(value: &types::ProviderLocation) -> Result<Self, Self::Error> {
        Self::new(value.download_url.clone())
    }
}

#[cfg(test)]
mod tests;
