use oci_client::errors::{OciDistributionError, OciErrorCode};
use trogon_sandbox_contract::DigestError;

use crate::RegistryHostError;

/// A registry operation failed or a registry response was refused.
#[derive(Debug, thiserror::Error)]
pub enum OciError {
    #[error("network error: {0}")]
    Network(#[source] OciDistributionError),

    #[error("artifact not found")]
    NotFound(#[source] OciDistributionError),

    #[error("unauthorized")]
    Unauthorized(#[source] OciDistributionError),

    #[error("digest mismatch: expected {expected}, got {actual}")]
    DigestMismatch { expected: String, actual: String },

    #[error("unsupported media type: {0}")]
    UnsupportedMediaType(String),

    #[error("registry rejected request: {0}")]
    RegistryRejected(String),

    /// The request did not get an answer from the registry: it failed to connect, was reset, or ran out of time.
    #[error("registry unreachable: {0}")]
    Unreachable(String),

    /// A request that changes the registry was sent but got no answer in time, so it may still take effect.
    #[error("registry did not answer: {0}")]
    Unanswered(String),

    /// The registry answered that it cannot serve the request now: a server error, a request timeout, or too many
    /// requests.
    #[error("registry unavailable: {0}")]
    Unavailable(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid reference: {0}")]
    InvalidReference(String),

    #[error("invalid digest: {0}")]
    InvalidDigest(#[from] DigestError),

    #[error("invalid registry: {0}")]
    InvalidRegistry(#[from] RegistryHostError),

    #[error("layout error: {0}")]
    Layout(String),

    #[error("configuration error: {0}")]
    Config(String),
}

impl From<OciDistributionError> for OciError {
    fn from(err: OciDistributionError) -> Self {
        match &err {
            // A 4xx with an error body reaches here without its status code; a rate limit is the one that clears.
            OciDistributionError::RegistryError { envelope, .. }
                if envelope
                    .errors
                    .iter()
                    .any(|error| matches!(error.code, OciErrorCode::Toomanyrequests)) =>
            {
                Self::Unavailable(err.to_string())
            }
            OciDistributionError::ImageManifestNotFoundError(_) | OciDistributionError::RegistryError { .. } => {
                Self::NotFound(err)
            }
            OciDistributionError::UnauthorizedError { .. } | OciDistributionError::AuthenticationFailure(_) => {
                Self::Unauthorized(err)
            }
            OciDistributionError::UnsupportedMediaTypeError(message) => Self::UnsupportedMediaType(message.clone()),
            OciDistributionError::ServerError { code, message, .. } => match *code {
                404 => Self::NotFound(err),
                401 | 403 => Self::Unauthorized(err),
                code => Self::from_status(code, format!("HTTP {code}: {message}")),
            },
            OciDistributionError::IoError(_) => Self::Io(std::io::Error::other(err.to_string())),
            _ => Self::Network(err),
        }
    }
}

impl OciError {
    /// The error for a registry answer with a non-success HTTP status `code`: `NotFound` for 404, `Unauthorized` for
    /// 401 and 403, `Unavailable` when the registry may answer differently later, `RegistryRejected` otherwise.
    pub(crate) fn from_status(code: u16, message: String) -> Self {
        match code {
            404 => Self::NotFound(OciDistributionError::ImageManifestNotFoundError(message)),
            401 | 403 => Self::Unauthorized(OciDistributionError::AuthenticationFailure(message)),
            408 | 429 | 500.. => Self::Unavailable(message),
            _ => Self::RegistryRejected(message),
        }
    }

    /// Whether the registry could not be reached: the request failed to connect, was reset, or timed out, so the same
    /// request can succeed later. A response the registry sent, a refusal, or a malformed artifact is not transient.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Unreachable(_)
                | Self::Unanswered(_)
                | Self::Unavailable(_)
                | Self::Network(OciDistributionError::RequestError(_))
        )
    }
}

#[cfg(test)]
mod tests;
