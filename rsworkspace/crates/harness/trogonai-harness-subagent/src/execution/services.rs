//! The service seam a turn runs through, and why calling it can fail.

use thiserror::Error;

use crate::communication::MutationError;
use crate::communication_store;
use crate::control_store;
use crate::text::CancellationReason;
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_text::is_terminal_safe;
use trogonai_harness_types::ModelFailureDiagnostic;
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::history::HistoryTurn;

/// A bounded failure reason built from a code and a detail.
///
/// The detail is cut to what the code and separator leave behind, and a detail that is not
/// terminal-safe is dropped whole rather than sanitised.
#[must_use]
pub fn failure_diagnostic_value(code: &str, detail: &str) -> CancellationReason {
    const SEPARATOR_BYTES: usize = 2;
    let prefix = prefix_by_bytes(code, ModelFailureDiagnostic::MAX_BYTES);
    let budget = ModelFailureDiagnostic::MAX_BYTES
        .saturating_sub(prefix.len())
        .saturating_sub(SEPARATOR_BYTES);
    let safe_detail = if is_terminal_safe(detail.as_bytes()) {
        prefix_by_bytes(detail, budget)
    } else {
        ""
    };
    if safe_detail.is_empty() {
        CancellationReason::new(prefix).unwrap_or(const { CancellationReason::from_static("failed") })
    } else {
        CancellationReason::new(format!("{prefix}: {safe_detail}")).unwrap_or_else(|| {
            CancellationReason::new(prefix).unwrap_or(const { CancellationReason::from_static("failed") })
        })
    }
}

/// Why a turn's own attempt at running failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Error)]
pub enum ServiceError {
    /// The turn could not be admitted onto the child's queue.
    #[error("that turn could not be admitted")]
    AdmissionFailed,
    /// The provider serving the turn failed it.
    #[error("the provider failed that turn")]
    ProviderFailed,
    /// The turn was cancelled before it finished.
    #[error("that turn was cancelled")]
    Cancelled,
    /// The turn's tool steps kept producing evidence it had already seen.
    #[error("that turn stopped because its tool steps produced no new evidence")]
    ToolProgressStalled,
    /// The turn spent every step its budget allows without finishing.
    #[error("that turn reached its step limit before finishing")]
    StepLimitReached,
    /// The turn's replies used every token its budget, its session's ceiling
    /// or a ceiling above it allows.
    #[error("that turn reached its token limit before finishing")]
    TokenLimitReached,
    /// The report the delegating agent was waiting on fell due before the turn finished.
    #[error("that turn's report fell due before it finished")]
    ReportDue,
}

/// Why starting a child could not be started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Error)]
pub enum StartError {
    /// The owner is shutting down and admits no more children.
    #[error("the owner is closed")]
    OwnerClosed,
    /// The child's run could not be started.
    #[error("that child could not be started")]
    ThreadSpawnFailed,
}

/// Why a child's control record could not be reached, locked or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Error)]
pub enum ControlError {
    /// There is no control record for that child.
    #[error("there is no control record for that child")]
    ChildNotFound,
    /// Another writer holds the child's control lock.
    #[error("another writer holds this child's control lock")]
    ControlLockBusy,
    /// This machine cannot take the lock the control record needs.
    #[error("this machine does not support locking the control record")]
    ControlLockUnsupported,
    /// The control store could not be read or written.
    #[error("the control store could not be reached")]
    ControlStoreFailed,
    /// The child's external process is already busy with another turn.
    #[error("that child's external process is already busy")]
    ExternalBusy,
}

/// Why reconciling a child's recorded tool activity against its history
/// failed.
#[derive(Debug, Error)]
pub enum ActivityReconcileError {
    /// The communication ledger could not be loaded.
    #[error(transparent)]
    Load(#[from] communication_store::LoadError),
    /// The communication ledger could not be saved.
    #[error(transparent)]
    Save(#[from] communication_store::SaveError),
    /// The repair itself was not one the ledger would hold.
    #[error(transparent)]
    Mutation(#[from] MutationError),
}

/// The execution memory a history turn carries, for the turns that carry one.
///
/// A compacted summary carries none; every other turn kind always does.
#[must_use]
pub fn history_execution(turn: &HistoryTurn) -> Option<&ExecutionMemory> {
    match turn {
        HistoryTurn::CompactedSummary(_) => None,
        HistoryTurn::Assistant(turn) => Some(&turn.execution),
        HistoryTurn::Interrupted(turn) => Some(&turn.execution),
    }
}

/// The stable, machine-readable reason a service call failed, for recording on
/// the control record.
#[must_use]
pub fn service_failure_reason(error: ServiceError) -> &'static str {
    match error {
        ServiceError::AdmissionFailed => "admission_failed",
        ServiceError::ProviderFailed => "provider_failed",
        ServiceError::Cancelled => "cancelled",
        ServiceError::ToolProgressStalled => "tool_progress_stalled",
        ServiceError::StepLimitReached => "step_limit_reached",
        ServiceError::TokenLimitReached => "token_limit",
        ServiceError::ReportDue => "report_due",
    }
}

/// Translates a control lock failure into the seam's own error.
#[must_use]
pub fn map_control_lock_error(error: control_store::LockError) -> ControlError {
    match error {
        control_store::LockError::Busy => ControlError::ControlLockBusy,
        control_store::LockError::Unsupported => ControlError::ControlLockUnsupported,
        control_store::LockError::Child(_) => ControlError::ControlStoreFailed,
    }
}

/// Translates a control load failure into the seam's own error.
#[must_use]
pub fn map_control_load_error(error: control_store::LoadError) -> ControlError {
    match error {
        control_store::LoadError::NotFound => ControlError::ChildNotFound,
        control_store::LoadError::Invalid
        | control_store::LoadError::UnsupportedSchema(_)
        | control_store::LoadError::TooLarge
        | control_store::LoadError::Child(_) => ControlError::ControlStoreFailed,
    }
}

/// Translates a control save failure into the seam's own error.
#[must_use]
pub fn map_control_save_error(error: control_store::SaveError) -> ControlError {
    match error {
        control_store::SaveError::IdentityMismatch
        | control_store::SaveError::TooLarge
        | control_store::SaveError::Inconsistent
        | control_store::SaveError::Child(_) => ControlError::ControlStoreFailed,
    }
}

#[cfg(test)]
mod tests;
