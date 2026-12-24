//! Runs a command only while its stream is still empty.

use trogon_decider::{
    Decider, Decision, DecisionError, EvolveError, SnapshotCadence, WritePrecondition, evaluate_decision,
};

/// Runs `C` under the runtime's [`WritePrecondition::NoStream`] guard.
///
/// A write gathered from an empty stream has no stream position to pin, so it expects the stream
/// to still be empty instead: any event appended since the gather is a write conflict, never an
/// unguarded append.
pub(crate) struct OnEmpty<'a, C>(pub(crate) &'a C);

impl<C> Decider for OnEmpty<'_, C>
where
    C: Decider,
    C::State: Clone,
    C::DecideError: 'static,
    EvolveError<C>: std::error::Error + 'static,
{
    type StreamId = C::StreamId;
    type State = C::State;
    type Event = C::Event;
    type DecideError = DecisionError<C::DecideError, EvolveError<C>>;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;
    const SNAPSHOT_CADENCE: SnapshotCadence = C::SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &C::StreamId {
        self.0.stream_id()
    }

    fn decide(state: &C::State, cmd: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let (_, events) = evaluate_decision(state.clone(), cmd.0)?;
        Ok(Decision::events(events))
    }
}
