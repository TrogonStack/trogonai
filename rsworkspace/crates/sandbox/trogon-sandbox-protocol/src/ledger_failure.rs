use crate::attempt_ledger_error::AttemptLedgerError;
use crate::provider_error::ProviderError;

/// A dispatch failure that can say which ledger failure, if any, is behind it: what
/// [`targeted_failure_reply`](crate::targeted_failure_reply) tells a failed launch apart from a dispatch the worker
/// could not act on by.
pub trait LedgerFailure {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError>;
}

impl LedgerFailure for AttemptLedgerError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        Some(self)
    }
}

impl LedgerFailure for ProviderError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Backend(error) => error.downcast_ref(),
            _ => None,
        }
    }
}

/// An error erased to a trait object, such as the one behind an `anyhow::Error`.
impl LedgerFailure for dyn std::error::Error + Send + Sync {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        self.downcast_ref()
    }
}
