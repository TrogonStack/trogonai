use crate::{Decider, Events, StreamPosition};

/// Whether to write a snapshot after an acknowledged append.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotDecision {
    /// Do not take a snapshot for this execution.
    Skip,
    /// Take a snapshot for this execution.
    Take,
}

/// Context passed to a [`SnapshotPolicy`] so it can decide whether to snapshot.
#[derive(Debug, Clone, Copy)]
pub struct DecideSnapshot<'a, C: Decider> {
    /// The command that produced the execution result.
    pub command: &'a C,
    /// The stream high-watermark after the append that may trigger a snapshot.
    ///
    /// Use this as the position for a new snapshot if the policy decides to snapshot.
    /// Do not use it as a gapless event count.
    pub stream_position: StreamPosition,
    /// Snapshot position before this execution replayed trailing events.
    ///
    /// `None` means execution started without a snapshot.
    pub snapshot_position: Option<StreamPosition>,
    /// State after replaying history and applying the newly decided events.
    pub state: &'a C::State,
    /// Events decided by this execution, already appended to the stream.
    pub events: &'a Events<C::Event>,
    /// Number of persisted stream events read after the snapshot position.
    pub replayed_event_count: u64,
    /// The runtime discarded an unusable snapshot and replayed from the beginning.
    /// The policy can request a replacement even before its normal threshold.
    pub discarded_snapshot: bool,
}

/// Chooses whether to snapshot after an append, including after recovery.
///
/// A policy may apply to every [`Decider`], to commands sharing a state type,
/// or to a single command. Pass a shared reference to reuse a policy across executions.
pub trait SnapshotPolicy<C: Decider> {
    /// Decides whether to take a snapshot for the given execution context.
    fn decide_snapshot(&self, context: DecideSnapshot<'_, C>) -> SnapshotDecision;
}

impl<C, P> SnapshotPolicy<C> for &P
where
    C: Decider,
    P: SnapshotPolicy<C> + ?Sized,
{
    fn decide_snapshot(&self, context: DecideSnapshot<'_, C>) -> SnapshotDecision {
        (*self).decide_snapshot(context)
    }
}
