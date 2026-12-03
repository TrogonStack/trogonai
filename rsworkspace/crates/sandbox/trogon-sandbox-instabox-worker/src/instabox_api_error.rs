use std::time::Duration;

use reqwest::StatusCode;
use trogon_sandbox_protocol::FileNotFoundError;

use crate::ApiErrorCode;

/// A call to the InstaBox API failed.
///
/// Upstream error bodies are reduced to their machine-readable code. Their messages are never retained.
#[derive(Debug, thiserror::Error)]
pub enum InstaboxApiError {
    #[error("the InstaBox API key cannot be encoded as an HTTP header")]
    ApiKeyHeader,
    #[error("the HTTP client could not be built")]
    Client(#[source] reqwest::Error),
    #[error("the InstaBox API request failed: {0}")]
    Transport(#[source] reqwest::Error),
    #[error("the InstaBox API endpoint cannot be used as a base URL")]
    UrlPath,
    #[error("the InstaBox API endpoint cannot address {0}")]
    Url(#[from] url::ParseError),
    #[error("InstaBox API returned HTTP {status}{}", code_suffix(.code))]
    Status {
        status: StatusCode,
        code: Option<ApiErrorCode>,
    },
    #[error("the InstaBox API response was not the expected JSON: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("the InstaBox API response was invalid: {0}")]
    Protocol(&'static str),
    #[error("the InstaBox API response exceeds {max_bytes} bytes")]
    ResponseTooLarge { max_bytes: usize },
    #[error("{0} was not found")]
    NotFound(&'static str),
    #[error("the InstaBox operation did not finish within {0:?}")]
    OperationTimeout(Duration),
    #[error("the InstaBox operation failed{}", code_suffix(.code))]
    OperationFailed { code: Option<ApiErrorCode> },
    #[error("an Idempotency-Key must be 1-200 printable ASCII characters")]
    InvalidIdempotencyKey,
    #[error("an operation id is required")]
    InvalidOperationId,
    #[error("a file path must be absolute, at most 4096 bytes, and contain no NUL")]
    InvalidFilePath,
    #[error("port access must be public or private")]
    InvalidPortAccess,
    #[error(transparent)]
    FileNotFound(FileNotFoundError),
}

fn code_suffix(code: &Option<ApiErrorCode>) -> String {
    code.as_ref().map(|code| format!(" ({code})")).unwrap_or_default()
}

impl InstaboxApiError {
    /// The machine-readable InstaBox error code, when the response carried one.
    pub fn code(&self) -> Option<&ApiErrorCode> {
        match self {
            Self::Status { code, .. } | Self::OperationFailed { code } => code.as_ref(),
            _ => None,
        }
    }

    /// InstaBox no longer has the resource.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_) | Self::FileNotFound(_))
            || matches!(self, Self::Status { status, .. } if *status == StatusCode::NOT_FOUND)
    }

    /// The request conflicted with an operation or an idempotency record.
    pub fn is_conflict(&self) -> bool {
        matches!(self, Self::Status { status, .. } if *status == StatusCode::CONFLICT)
    }

    /// InstaBox reports that another operation is active.
    pub fn is_operation_conflict(&self) -> bool {
        self.code().is_some_and(|code| code.as_str() == "operation_conflict")
    }

    /// The machine is not running the requested command or file operation.
    pub fn is_machine_not_running(&self) -> bool {
        self.code().is_some_and(|code| code.as_str() == "machine_not_running")
    }
}
