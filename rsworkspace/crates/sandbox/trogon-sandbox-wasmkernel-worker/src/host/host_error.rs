use std::io;

use trogon_sandbox_wasmkernel_protocol::{ErrorCode, FrameError, ProtocolVersion};

/// Why a host cannot start or no longer serves its lease.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("the host did not start: {0}")]
    Spawn(#[source] io::Error),
    #[error("the host has no piped stdin and stdout")]
    NoPipes,
    #[error("the host did not start its sandbox in time")]
    NotReady,
    #[error("the host printed no report")]
    NoReport,
    #[error("the host cannot run a sandbox: {0}")]
    Unavailable(String),
    #[error("the host starts another kind of sandbox than it was asked for")]
    OtherSandbox,
    #[error("the lease ended before its sandbox ran")]
    Stopped,
    /// The host's own words, which can name the operator's files.
    #[error("the host failed with {code:?}: {message}")]
    Failed { code: ErrorCode, message: String },
    #[error("the host's stream: {0}")]
    Stream(#[from] FrameError),
    #[error(
        "the host speaks protocol version {theirs}, this worker {}",
        ProtocolVersion::CURRENT
    )]
    Version { theirs: ProtocolVersion },
    #[error("the host sent an unexpected message")]
    OutOfTurn,
    #[error("the sandbox has ended")]
    Gone,
    #[error("the host has not ended")]
    StillRuns,
}
