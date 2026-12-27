use trogon_sandbox_contract::LeaseError;
use trogon_sandbox_wasmkernel_protocol::{
    CommandError as InvalidCommand, EnvError, ErrorCode, GuestPathError, TimeLimitError,
};

use crate::host::HostError;

/// Why a command was not run or its end is not known.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CommandError {
    #[error("interactive stdin is not supported, because a wasmkernel command gets its whole stdin when it starts")]
    InteractiveStdin,
    #[error("a command that lasts as long as its lease is not supported; set timeout_seconds")]
    LeaseDeadline,
    #[error("process names and readiness probes are not supported")]
    NamedProcess,
    #[error("launch cancellation is not supported")]
    LaunchCancellation,
    #[error("run_as_user must be user or root, the accounts of the guest")]
    User,
    #[error("env holds a name that is not a shell variable name")]
    EnvName,
    #[error(transparent)]
    Command(#[from] InvalidCommand),
    #[error(transparent)]
    Env(#[from] EnvError),
    #[error("cwd: {0}")]
    Cwd(#[from] GuestPathError),
    #[error("timeout_seconds must be from 1 to {max_seconds} on this worker")]
    TimeLimit { max_seconds: u64 },
    #[error("the lease already runs {limit} commands")]
    Concurrency { limit: usize },
    #[error(
        "the command, its env and its cwd take more than the 64512 bytes a wasmkernel guest accepts at once; pass the data as a file"
    )]
    TooLong,
    /// The guest's or the host's own words about this request.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Host(#[from] HostError),
}

impl CommandError {
    /// What a host's answer to a run means. `limit` is how many commands the lease may have at once.
    pub(crate) fn from_host(error: HostError, limit: usize) -> Self {
        match error {
            HostError::Failed { code, message } => match code {
                ErrorCode::CommandTooLong => Self::TooLong,
                ErrorCode::LimitReached => Self::Concurrency { limit },
                ErrorCode::SandboxEnded => Self::Host(HostError::Gone),
                _ => Self::Refused(message),
            },
            error => Self::Host(error),
        }
    }

    pub(crate) fn denial(self) -> LeaseError {
        match self {
            Self::Concurrency { limit } => LeaseError::CommandConcurrencyLimit { limit },
            Self::Refused(_) | Self::Host(_) => LeaseError::Backend {
                message: self.to_string(),
            },
            _ => LeaseError::InvalidSpec {
                reason: self.to_string(),
            },
        }
    }
}

impl From<TimeLimitError> for CommandError {
    fn from(error: TimeLimitError) -> Self {
        Self::Refused(error.to_string())
    }
}
