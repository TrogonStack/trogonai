//! What has happened to a child, in the order it happened.

use trogonai_harness_types::{SessionId, time::UnixMillis};

use crate::lifecycle::State;
use crate::name::{OperationId, SubagentName};
use crate::queue::QueueStatus;
use crate::text::CancellationReason;

/// One thing that happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    /// The child was started.
    Created,
    /// Somebody asked it to do something.
    MessageQueued {
        /// Which queued turn.
        message_id: OperationId,
    },
    /// It was moved under a different parent, or out from under one.
    RelationshipChanged {
        /// Whose child it was.
        previous_parent_id: Option<SessionId>,
        /// Whose child it is now.
        parent_id: Option<SessionId>,
    },
    /// What it is was changed.
    Configured,
    /// It moved through its lifecycle.
    LifecycleChanged {
        /// Where it was.
        previous: State,
        /// Where it is now.
        current: State,
    },
    /// One queued turn moved.
    WorkTransition {
        /// Which queued turn.
        work_item_id: OperationId,
        /// Where it was, if it was anywhere.
        previous: Option<QueueStatus>,
        /// Where it is now.
        current: QueueStatus,
        /// Why it moved, when there is anything to say about it.
        reason: Option<CancellationReason>,
    },
    /// A child reported reaching a named point.
    MilestoneEmitted {
        /// Which operation reported it.
        operation_id: OperationId,
        /// Which child got there.
        source_child_id: SessionId,
        /// Who is being told.
        target_parent_id: SessionId,
        /// Which queued turn it got there during.
        work_item_id: OperationId,
        /// Which point it reached.
        name: SubagentName,
    },
}

impl EventKind {
    /// The spelling this kind of event is written under.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::MessageQueued { .. } => "message_queued",
            Self::RelationshipChanged { .. } => "relationship_changed",
            Self::Configured => "configured",
            Self::LifecycleChanged { .. } => "lifecycle_changed",
            Self::WorkTransition { .. } => "work_transition",
            Self::MilestoneEmitted { .. } => "milestone_emitted",
        }
    }
}

/// One thing that happened, and when.
///
/// `sequence` orders events within a child; `revision` says which version of
/// that child the event describes. Both travel with the event because a reader
/// that has fallen behind needs to know not just what it missed but whether what
/// it already holds is still current.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Where this event falls among the child's events.
    pub sequence: u64,
    /// Which version of the child it describes.
    pub revision: u64,
    /// What this event is called. The manager issues it.
    pub id: OperationId,
    /// When it happened.
    pub timestamp_ms: UnixMillis,
    /// What happened.
    pub kind: EventKind,
}

#[cfg(test)]
mod tests;
