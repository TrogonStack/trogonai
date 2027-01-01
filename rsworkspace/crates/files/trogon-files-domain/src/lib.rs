//! Files domain: the `FileImport` decider, its commands, its query and its
//! command authorizer (ADR#0108).
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod authorization;
mod commands;
pub mod constants;
mod queries;

pub use authorization::{FileImportAuthorizer, FilesCommand, FilesPrincipals, FilesRole};
pub use commands::domain;
pub use commands::{
    AbandonFileImportAttempt, AbandonFileImportAttemptError, CommandWireError, EvolveError, FileImportState,
    ForeignStorageRefError, ImportFile, ImportFileError, RecordFileFetchFailure, RecordFileFetchFailureError,
    RecordFileStored, RecordFileStoredError, RetryFileImport, RetryFileImportError, StartFileImportAttempt,
    StartFileImportAttemptError, StateInvariantError, evolve,
};
pub use queries::{GetFileImport, GetFileImportError};
