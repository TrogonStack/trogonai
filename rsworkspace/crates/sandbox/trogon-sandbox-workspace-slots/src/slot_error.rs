use std::{io, path::PathBuf, process::ExitStatus};

use crate::{BranchNameError, RepositoryId};

#[derive(Debug, thiserror::Error)]
pub enum SlotError {
    #[error("workspace pool root must be an absolute canonical UTF-8 path")]
    InvalidRoot,
    #[error("expected a private operator-owned directory or regular file at {0}")]
    UntrustedPath(PathBuf),
    #[error("directory identity changed at {0}")]
    DirectoryChanged(PathBuf),
    #[error("workspace pool is not initialized")]
    Uninitialized,
    #[error("slot count differs from the initialized pool")]
    SlotCountMismatch,
    #[error("repository {0} is not configured")]
    UnknownRepository(RepositoryId),
    #[error("no workspace slot is available")]
    Exhausted,
    #[error("workspace slot is in use")]
    Busy,
    #[error("workspace reservation was already released")]
    Released,
    #[error("workspace reservation was not found")]
    ReservationNotFound,
    #[error("workspace reservation does not belong to this request or slot")]
    ReservationMismatch,
    #[error("workspace reservation was interrupted and must be explicitly released")]
    Interrupted,
    #[error("workspace path is outside the managed slot set")]
    UnknownSlot,
    #[error("managed workspace must be empty before acquisition")]
    UnexpectedContents,
    #[error("requested ref or commit is unavailable upstream")]
    RevisionUnavailable,
    #[error("upstream returned an invalid object ID")]
    InvalidUpstreamRevision,
    #[error("workspace preparation failed and its reservation needs operator recovery")]
    AcquisitionCleanup {
        #[source]
        preparation: Box<SlotError>,
        cleanup: Box<SlotError>,
    },
    #[error("git {operation} exited with {status}")]
    Git {
        operation: &'static str,
        status: ExitStatus,
    },
    #[error("could not start git {operation}")]
    GitStart {
        operation: &'static str,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Branch(#[from] BranchNameError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    State(#[from] serde_json::Error),
}
