//! How each domain refusal reports under the Files module's error domain.
//!
//! A no-change refusal is how a redelivered command learns its effect is
//! already recorded, so the host answers it as an acceptance with no events.
//! A corrupt-state refusal is a storage fault, never the caller's mistake.

use trogon_files_domain::{
    AbandonFileImportAttemptError, ImportFileError, RecordFileFetchFailureError, RecordFileStoredError,
    RetryFileImportError, StartFileImportAttemptError,
};

pub trait Refusal: std::error::Error {
    /// The `google.rpc.ErrorInfo.reason` this refusal reports.
    fn code(&self) -> &'static str;

    fn is_no_change(&self) -> bool;

    fn is_corrupt_state(&self) -> bool;
}

impl Refusal for ImportFileError {
    fn code(&self) -> &'static str {
        self.reason_code()
    }

    fn is_no_change(&self) -> bool {
        ImportFileError::is_no_change(self)
    }

    fn is_corrupt_state(&self) -> bool {
        matches!(self, Self::CorruptState(_))
    }
}

impl Refusal for StartFileImportAttemptError {
    fn code(&self) -> &'static str {
        self.reason_code()
    }

    fn is_no_change(&self) -> bool {
        StartFileImportAttemptError::is_no_change(self)
    }

    fn is_corrupt_state(&self) -> bool {
        matches!(self, Self::CorruptState(_))
    }
}

impl Refusal for RecordFileStoredError {
    fn code(&self) -> &'static str {
        self.reason_code()
    }

    fn is_no_change(&self) -> bool {
        RecordFileStoredError::is_no_change(self)
    }

    fn is_corrupt_state(&self) -> bool {
        matches!(self, Self::CorruptState(_))
    }
}

impl Refusal for RecordFileFetchFailureError {
    fn code(&self) -> &'static str {
        self.reason_code()
    }

    fn is_no_change(&self) -> bool {
        RecordFileFetchFailureError::is_no_change(self)
    }

    fn is_corrupt_state(&self) -> bool {
        matches!(self, Self::CorruptState(_))
    }
}

impl Refusal for AbandonFileImportAttemptError {
    fn code(&self) -> &'static str {
        self.reason_code()
    }

    fn is_no_change(&self) -> bool {
        AbandonFileImportAttemptError::is_no_change(self)
    }

    fn is_corrupt_state(&self) -> bool {
        matches!(self, Self::CorruptState(_))
    }
}

impl Refusal for RetryFileImportError {
    fn code(&self) -> &'static str {
        self.reason_code()
    }

    fn is_no_change(&self) -> bool {
        RetryFileImportError::is_no_change(self)
    }

    fn is_corrupt_state(&self) -> bool {
        matches!(self, Self::CorruptState(_))
    }
}
