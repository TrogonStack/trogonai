use reqwest::StatusCode;
use trogon_sandbox_protocol::FileNotFoundError;

use crate::constants::{CODE_MEMORY_NOT_SAVED, CODE_TRY_AGAIN};
use crate::{ApiErrorCode, GuestCommandError};

/// A call to the Agent37 API failed.
#[derive(Debug, thiserror::Error)]
pub enum Agent37ApiError {
    #[error("the HTTP client could not be built")]
    Client(#[source] reqwest::Error),
    #[error("the Agent37 API request failed: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("the Agent37 API endpoint cannot address {0}")]
    Url(#[from] url::ParseError),
    #[error("Agent37 API returned HTTP {status}{}", code_suffix(.code))]
    Status {
        status: StatusCode,
        code: Option<ApiErrorCode>,
    },
    #[error("the Agent37 workspace wallet cannot cover this instance; fund it at the Agent37 billing dashboard")]
    InsufficientBalance,
    #[error("the instance is suspended for non-payment; fund the Agent37 wallet")]
    InstanceSuspended,
    #[error("the Agent37 API response was not the expected JSON: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("{0} was not found")]
    NotFound(&'static str),
    #[error("a guest file read needs a non-empty path without NUL at a chunk boundary")]
    InvalidReadPosition,
    #[error("the guest command could not be built")]
    Command(#[from] GuestCommandError),
    #[error("the guest file read failed with exit code {0}")]
    GuestRead(i32),
    #[error("the guest file read was cut short by the exec output cap")]
    ReadTruncated,
    #[error("the guest returned malformed base64: {0}")]
    Encoding(#[from] base64::DecodeError),
    #[error(transparent)]
    FileNotFound(FileNotFoundError),
}

fn code_suffix(code: &Option<ApiErrorCode>) -> String {
    code.as_ref().map(|code| format!(" ({code})")).unwrap_or_default()
}

impl Agent37ApiError {
    fn has_code(&self, wanted: &str) -> bool {
        matches!(self, Self::Status { code: Some(code), .. } if code.as_str() == wanted)
    }

    /// Agent37 hit a transient state conflict and asks the caller to retry with backoff.
    pub fn is_try_again(&self) -> bool {
        self.has_code(CODE_TRY_AGAIN)
    }

    /// A sleep left the instance asleep without its memory.
    pub fn is_memory_not_saved(&self) -> bool {
        self.has_code(CODE_MEMORY_NOT_SAVED)
    }
}
