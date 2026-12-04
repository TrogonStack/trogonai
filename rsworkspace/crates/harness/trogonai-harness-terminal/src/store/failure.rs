//! Where a fault may be injected, and what to make of one found during close
//! recovery.

/// A place in the store's write path a test may ask it to fail at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailurePoint {
    /// Granting authority over a session.
    Grant,
    /// Starting a session.
    Start,
    /// Appending output.
    Append,
    /// Acknowledging output as read.
    Acknowledgement,
    /// Cancelling attention or a write lease.
    Cancellation,
    /// Replacing a saved screen.
    CheckpointReplacement,
    /// Revoking authority.
    Revoke,
    /// Closing a session.
    Close,
    /// Finalizing a session that already exited.
    Finalization,
    /// Saving the record while reconciling the session's authority.
    ///
    /// This point exists only so that branch has Rust coverage.
    ReconcileAuthority,
    /// After the journal file is created.
    AfterJournalCreate,
    /// After the authority proof is written.
    AfterProofWrite,
    /// After the authority record is written.
    AfterAuthorityWrite,
    /// After a close's authority record is written.
    AfterCloseAuthorityWrite,
    /// After a close's session record is written.
    AfterCloseRecordWrite,
    /// After a close's authority-revoked event is written.
    AfterCloseAuthorityEvent,
    /// After a close's lifecycle record is written.
    AfterCloseLifecycleRecord,
    /// After a close's lifecycle event is written.
    AfterCloseLifecycleEvent,
    /// After a close finishes cleaning up.
    AfterCloseCleanup,
    /// Before close recovery would run out of memory.
    BeforeCloseRecoveryOom,
    /// Before close recovery would run out of capability.
    BeforeCloseRecoveryCapability,
    /// After the journal is synced.
    AfterJournalSync,
    /// After a checkpoint is written.
    AfterCheckpointWrite,
    /// After a checkpoint record is written.
    AfterCheckpointRecord,
    /// After an event is written.
    AfterEventWrite,
    /// After an acknowledgement record is written.
    AfterAcknowledgementRecord,
    /// After an eviction record is written.
    AfterEvictionRecord,
}

/// What becomes of a record found corrupt or unreadable during close
/// recovery: set aside, or let the caller see the fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseRecoveryErrorClass {
    /// Set the record aside rather than let the fault propagate.
    Isolate,
    /// Let the caller see the fault.
    Propagate,
}

/// The close-recovery faults [`classify_close_recovery_error`] tells apart
/// from everything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseRecoveryFault {
    /// A close transaction that failed its own validation.
    InvalidCloseTransaction,
    /// A close-transaction file longer than a reader would accept.
    StreamTooLong,
    /// Any other fault.
    Other,
}

/// Whether a fault found reconciling a close transaction should be isolated
/// or let through.
///
/// A close transaction that does not parse or does not validate is set aside:
/// the session it half-describes is not lost, only left for a later pass to
/// isolate. Anything else, including running out of memory, is a fault the
/// caller needs to see.
#[must_use]
pub const fn classify_close_recovery_error(fault: CloseRecoveryFault) -> CloseRecoveryErrorClass {
    match fault {
        CloseRecoveryFault::InvalidCloseTransaction | CloseRecoveryFault::StreamTooLong => {
            CloseRecoveryErrorClass::Isolate
        }
        CloseRecoveryFault::Other => CloseRecoveryErrorClass::Propagate,
    }
}

#[cfg(test)]
mod tests;
