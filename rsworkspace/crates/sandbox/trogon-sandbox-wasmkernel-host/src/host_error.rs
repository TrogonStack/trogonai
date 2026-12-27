use std::io;

use trogon_sandbox_wasmkernel_protocol::{ErrorCode, FrameError, ProtocolVersion, TimeLimitError};

use crate::error_code::error_code;
use crate::kernels_error::KernelsError;
use crate::private_dir_error::PrivateDirError;
use crate::saved_state_error::SavedStateError;

/// Why the host cannot start or go on.
#[derive(Debug, thiserror::Error)]
pub(crate) enum HostError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("kernels: {0}")]
    Kernels(#[from] KernelsError),
    #[error(transparent)]
    PrivateDir(#[from] PrivateDirError),
    #[error(transparent)]
    SavedState(#[from] SavedStateError),
    #[error(transparent)]
    Sandbox(#[from] wasmkernel_sandbox::Error),
    #[error("limits: {0}")]
    TimeLimit(#[from] TimeLimitError),
    #[error("no state dir was given")]
    NoStateDir,
    #[error("the shared cache dir holds a saved sandbox, and a lease may only start from the prepared base")]
    ForeignSave,
    #[error("the command of the doctor ended with {0:?}")]
    Doctor(wasmkernel_sandbox::Exit),
    #[error("the worker's stream: {0}")]
    Worker(#[from] FrameError),
    #[error(
        "the worker speaks protocol version {theirs}, this host {}",
        ProtocolVersion::CURRENT
    )]
    Version { theirs: ProtocolVersion },
    #[error("{0}")]
    OutOfTurn(&'static str),
    #[error("the sandbox ended: {0}")]
    Ended(String),
}

impl HostError {
    pub(crate) fn code(&self) -> ErrorCode {
        match self {
            Self::Worker(_) | Self::OutOfTurn(_) => ErrorCode::Protocol,
            Self::Version { .. } => ErrorCode::VersionMismatch,
            Self::Ended(_) => ErrorCode::SandboxEnded,
            Self::SavedState(_) => ErrorCode::RestoreFailed,
            Self::Sandbox(e) => error_code(e),
            Self::Io(_)
            | Self::Kernels(_)
            | Self::PrivateDir(_)
            | Self::TimeLimit(_)
            | Self::NoStateDir
            | Self::ForeignSave
            | Self::Doctor(_) => ErrorCode::Other,
        }
    }
}
