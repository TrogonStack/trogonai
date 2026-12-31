use super::{DecideSnapshot, SnapshotDecision};
use crate::Decider;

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
