//! The code each domain refusal reports under the Files module's domain, and
//! which refusals are no change at all.
//!
//! A no-change refusal is how a redelivered command learns its effect is
//! already recorded, so the host answers it as an acceptance with no events.

use trogon_files_domain::{
    AbandonFileImportAttemptError, ImportFileError, RecordFileFetchFailureError, RecordFileStoredError,
    RetryFileImportError, StartFileImportAttemptError,
};

pub trait Refusal: std::error::Error {
    /// The `google.rpc.ErrorInfo.reason` this refusal reports.
    fn code(&self) -> &'static str;

    fn is_no_change(&self) -> bool;
}

impl Refusal for ImportFileError {
    fn code(&self) -> &'static str {
        match self {
            Self::NoChange { .. } => "NO_CHANGE",
            Self::ProviderRefMismatch { .. } => "PROVIDER_REF_MISMATCH",
        }
    }

    fn is_no_change(&self) -> bool {
        ImportFileError::is_no_change(self)
    }
}

impl Refusal for StartFileImportAttemptError {
    fn code(&self) -> &'static str {
        match self {
            Self::NoChange { .. } => "NO_CHANGE",
            Self::UnknownAttempt { .. } => "UNKNOWN_ATTEMPT",
            Self::AttemptClosed { .. } => "ATTEMPT_CLOSED",
            Self::Deadline(_) => "DEADLINE_UNREPRESENTABLE",
        }
    }

    fn is_no_change(&self) -> bool {
        StartFileImportAttemptError::is_no_change(self)
    }
}

impl Refusal for RecordFileStoredError {
    fn code(&self) -> &'static str {
        match self {
            Self::NoChange { .. } => "NO_CHANGE",
            Self::UnknownAttempt { .. } => "UNKNOWN_ATTEMPT",
            Self::AttemptClosed { .. } => "ATTEMPT_CLOSED",
            Self::ForeignStorageRef { .. } => "FOREIGN_STORAGE_REF",
            Self::TooLarge { .. } => "TOO_LARGE",
        }
    }

    fn is_no_change(&self) -> bool {
        RecordFileStoredError::is_no_change(self)
    }
}

impl Refusal for RecordFileFetchFailureError {
    fn code(&self) -> &'static str {
        match self {
            Self::NoChange { .. } => "NO_CHANGE",
            Self::UnknownAttempt { .. } => "UNKNOWN_ATTEMPT",
            Self::AttemptClosed { .. } => "ATTEMPT_CLOSED",
        }
    }

    fn is_no_change(&self) -> bool {
        RecordFileFetchFailureError::is_no_change(self)
    }
}

impl Refusal for AbandonFileImportAttemptError {
    fn code(&self) -> &'static str {
        match self {
            Self::NoChange { .. } => "NO_CHANGE",
            Self::UnknownAttempt { .. } => "UNKNOWN_ATTEMPT",
            Self::AttemptClosed { .. } => "ATTEMPT_CLOSED",
            Self::DeadlineNotPassed { .. } => "DEADLINE_NOT_PASSED",
            Self::NotStarted { .. } => "ATTEMPT_NOT_STARTED",
            Self::AlreadyStarted { .. } => "ATTEMPT_ALREADY_STARTED",
            Self::UnreadableDeadline => "UNREADABLE_DEADLINE",
        }
    }

    fn is_no_change(&self) -> bool {
        AbandonFileImportAttemptError::is_no_change(self)
    }
}

impl Refusal for RetryFileImportError {
    fn code(&self) -> &'static str {
        match self {
            Self::NoChange { .. } => "NO_CHANGE",
            Self::NotFound { .. } => "FILE_IMPORT_NOT_FOUND",
            Self::UnknownRequester { .. } => "UNKNOWN_REQUESTER",
            Self::AttemptsExhausted(_) => "ATTEMPTS_EXHAUSTED",
        }
    }

    fn is_no_change(&self) -> bool {
        RetryFileImportError::is_no_change(self)
    }
}
