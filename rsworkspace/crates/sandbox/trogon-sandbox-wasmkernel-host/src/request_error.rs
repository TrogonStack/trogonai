use std::io;

use trogon_sandbox_wasmkernel_protocol::ErrorCode;

use crate::constants::MAX_COMMAND_BYTES;
use crate::error_code::error_code;

/// Why one request failed. The host goes on.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RequestError {
    #[error(transparent)]
    Sandbox(#[from] wasmkernel_sandbox::Error),
    #[error("the saved state was not written: {0}")]
    Io(#[from] io::Error),
    #[error("the quoted command, its environment and its cwd are over {MAX_COMMAND_BYTES} bytes")]
    CommandTooLong,
    #[error("a request with this id has not ended")]
    DuplicateId,
    #[error("limit-reached: {0}")]
    LimitReached(&'static str),
}

impl RequestError {
    pub(crate) fn code(&self) -> ErrorCode {
        match self {
            Self::Sandbox(e) => error_code(e),
            Self::Io(_) => ErrorCode::Other,
            Self::CommandTooLong => ErrorCode::CommandTooLong,
            Self::DuplicateId => ErrorCode::DuplicateId,
            Self::LimitReached(_) => ErrorCode::LimitReached,
        }
    }
}
