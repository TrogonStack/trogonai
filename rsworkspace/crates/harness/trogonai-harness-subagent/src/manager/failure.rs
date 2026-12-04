//! Why a manager call did not do what it was asked.

use trogonai_harness_session::child_store::ChildStoreError;
use trogonai_harness_session::log::SessionOpenError;
use trogonai_harness_session::subagent_control::SubagentControlError;

use crate::control_store;
use crate::relationship_index::IndexError;

/// What went wrong, in the words a caller is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureCode {
    /// The session the call was made on behalf of could not be opened.
    CallerUnavailable,
    /// The child the call names could not be opened.
    ChildUnavailable,
    /// The child has no control record to act on.
    ControlNotFound,
    /// The call changes something and did not carry an operation id.
    OperationIdRequired,
    /// The operation id is not one this runtime would have issued.
    InvalidOperationId,
    /// That operation id was already used for a different request.
    OperationConflict,
    /// That operation id was used before, and its receipt is no longer kept.
    OperationReplayExpired,
    /// The record moved since the generation the caller expected.
    StaleGeneration,
    /// The child is not in a state this call may be made against.
    InvalidState,
    /// Changing this relationship needs an approval the caller does not hold.
    RelationshipAuthorizationRequired,
    /// The parent the call asks for would put the child below itself.
    RelationshipCycle,
    /// The child already hangs off a parent.
    RelationshipAlreadyParented,
    /// The child hangs off nothing, so there is nothing to detach.
    RelationshipMissingParent,
    /// The child runs one turn and is gone, so nothing may be sent to it.
    OneOffNotMessageable,
    /// A milestone was reported against a child that is not working.
    MilestoneRequiresActiveWork,
    /// A milestone was reported by somebody other than the child itself.
    InvalidMilestoneCaller,
    /// The child is not working, so there is no work to speak about.
    NoActiveWork,
    /// The milestone reported is not one the child said it would reach.
    UndeclaredMilestone,
    /// Another writer holds this child's control lock.
    ControlLockBusy,
    /// This machine cannot take the lock the control record needs.
    ControlLockUnsupported,
    /// What is filed as the control record is not one.
    ControlRecordInvalid,
    /// The control record holds more than the runtime will read or write.
    ControlRecordTooLarge,
    /// The child's mailbox holds as much as it will hold.
    CommunicationCapacityExceeded,
    /// Something on the way to the record is not the runtime's to follow.
    ControlPathUnsafe,
    /// The write landed or did not, and which cannot be told from here.
    ControlCommitIndeterminate,
    /// There is no session stored under that name.
    SessionNotFound,
    /// The tree moved underneath the call.
    GraphChanged,
    /// The parent chain runs deeper than the runtime will walk.
    GraphTooDeep,
    /// The snapshot query asks for something a snapshot cannot answer.
    InvalidSnapshotQuery,
    /// There is no next generation to give.
    GenerationExhausted,
    /// The store would not answer.
    StoreFailure,
    /// The child asked for a git worktree of its own and none could be made,
    /// so it was not started rather than started in its parent's checkout.
    IsolationUnavailable,
}

impl FailureCode {
    /// The word a caller is shown this code as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CallerUnavailable => "caller_unavailable",
            Self::ChildUnavailable => "child_unavailable",
            Self::ControlNotFound => "control_not_found",
            Self::OperationIdRequired => "operation_id_required",
            Self::InvalidOperationId => "invalid_operation_id",
            Self::OperationConflict => "operation_conflict",
            Self::OperationReplayExpired => "operation_replay_expired",
            Self::StaleGeneration => "stale_generation",
            Self::InvalidState => "invalid_state",
            Self::RelationshipAuthorizationRequired => "relationship_authorization_required",
            Self::RelationshipCycle => "relationship_cycle",
            Self::RelationshipAlreadyParented => "relationship_already_parented",
            Self::RelationshipMissingParent => "relationship_missing_parent",
            Self::OneOffNotMessageable => "one_off_not_messageable",
            Self::MilestoneRequiresActiveWork => "milestone_requires_active_work",
            Self::InvalidMilestoneCaller => "invalid_milestone_caller",
            Self::NoActiveWork => "no_active_work",
            Self::UndeclaredMilestone => "undeclared_milestone",
            Self::ControlLockBusy => "control_lock_busy",
            Self::ControlLockUnsupported => "control_lock_unsupported",
            Self::ControlRecordInvalid => "control_record_invalid",
            Self::ControlRecordTooLarge => "control_record_too_large",
            Self::CommunicationCapacityExceeded => "communication_capacity_exceeded",
            Self::ControlPathUnsafe => "control_path_unsafe",
            Self::ControlCommitIndeterminate => "control_commit_indeterminate",
            Self::SessionNotFound => "session_not_found",
            Self::GraphChanged => "graph_changed",
            Self::GraphTooDeep => "graph_too_deep",
            Self::InvalidSnapshotQuery => "invalid_snapshot_query",
            Self::GenerationExhausted => "generation_exhausted",
            Self::StoreFailure => "store_failure",
            Self::IsolationUnavailable => crate::child_worktree::ISOLATION_UNAVAILABLE,
        }
    }
}

/// A refusal, and whether the same call could land differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Failure {
    /// What went wrong.
    pub code: FailureCode,
    /// Whether making the same call again could plausibly succeed.
    pub retryable: bool,
}

impl Failure {
    /// A refusal from a call that changes something.
    ///
    /// Four codes are worth another attempt: a lock somebody else holds, a tree
    /// that moved, a write whose landing is unknown, and a record read at a
    /// generation that has since moved on. Every one of them describes a race
    /// rather than a decision.
    #[must_use]
    pub const fn execute(code: FailureCode) -> Self {
        Self {
            code,
            retryable: matches!(
                code,
                FailureCode::ControlLockBusy
                    | FailureCode::GraphChanged
                    | FailureCode::ControlCommitIndeterminate
                    | FailureCode::StaleGeneration
            ),
        }
    }

    /// A refusal from a tree snapshot.
    ///
    /// A snapshot takes no locks and writes nothing, so the only race it can
    /// lose is to a tree that moved while it was walking.
    #[must_use]
    pub const fn snapshot(code: FailureCode) -> Self {
        Self {
            code,
            retryable: matches!(code, FailureCode::GraphChanged),
        }
    }
}

impl From<SubagentControlError> for FailureCode {
    fn from(error: SubagentControlError) -> Self {
        match error {
            SubagentControlError::Open(SessionOpenError::NotFound) | SubagentControlError::Candidate(_) => {
                Self::SessionNotFound
            }
            SubagentControlError::Open(SessionOpenError::PathUnsafe | SessionOpenError::PermissionsUnsupported) => {
                Self::ControlPathUnsafe
            }
            SubagentControlError::ChildStore(error) => Self::from(error),
            SubagentControlError::Open(_) | SubagentControlError::StoreUnavailable => Self::StoreFailure,
        }
    }
}

impl From<ChildStoreError> for FailureCode {
    /// What the branch a record lives in refused.
    fn from(error: ChildStoreError) -> Self {
        match error {
            ChildStoreError::PathUnsafe | ChildStoreError::PermissionsUnsupported => Self::ControlPathUnsafe,
            ChildStoreError::CommitIndeterminate => Self::ControlCommitIndeterminate,
            ChildStoreError::LockBusy => Self::ControlLockBusy,
            ChildStoreError::LockUnsupported => Self::ControlLockUnsupported,
            _ => Self::StoreFailure,
        }
    }
}

impl From<control_store::LoadError> for FailureCode {
    fn from(error: control_store::LoadError) -> Self {
        match error {
            control_store::LoadError::NotFound => Self::ControlNotFound,
            control_store::LoadError::Invalid | control_store::LoadError::UnsupportedSchema(_) => {
                Self::ControlRecordInvalid
            }
            control_store::LoadError::TooLarge => Self::ControlRecordTooLarge,
            control_store::LoadError::Child(error) => Self::from(error),
        }
    }
}

impl From<control_store::SaveError> for FailureCode {
    fn from(error: control_store::SaveError) -> Self {
        match error {
            control_store::SaveError::IdentityMismatch | control_store::SaveError::Inconsistent => {
                Self::ControlRecordInvalid
            }
            control_store::SaveError::TooLarge => Self::ControlRecordTooLarge,
            control_store::SaveError::Child(error) => Self::from(error),
        }
    }
}

impl From<control_store::LockError> for FailureCode {
    fn from(error: control_store::LockError) -> Self {
        match error {
            control_store::LockError::Busy => Self::ControlLockBusy,
            control_store::LockError::Unsupported => Self::ControlLockUnsupported,
            control_store::LockError::Child(error) => Self::from(error),
        }
    }
}

impl From<IndexError> for FailureCode {
    fn from(error: IndexError) -> Self {
        match error {
            IndexError::LockBusy => Self::ControlLockBusy,
            IndexError::LockUnsupported => Self::ControlLockUnsupported,
            IndexError::PathUnsafe => Self::ControlPathUnsafe,
            IndexError::CommitIndeterminate => Self::ControlCommitIndeterminate,
            IndexError::SessionNotFound => Self::SessionNotFound,
            IndexError::GenerationExhausted => Self::GenerationExhausted,
            IndexError::StaleCursor => Self::GraphChanged,
            IndexError::InvalidCursor
            | IndexError::InvalidIndex
            | IndexError::SlotExhausted
            | IndexError::StoreUnavailable
            | IndexError::RecoveryRequired
            | IndexError::Cancelled => Self::StoreFailure,
        }
    }
}

#[cfg(test)]
mod tests;
