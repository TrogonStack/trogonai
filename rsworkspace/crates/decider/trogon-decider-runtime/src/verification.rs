use trogon_decider_engine::evaluate_decision;

use crate::{Decider, DecisionError, Event, EventEncode, EventType, EvolveError, TerminalOutcome};

type Failure<C> = DecisionError<<C as Decider>::DecideError, EvolveError<C>, TerminalOutcome<C>>;

/// Checks a command before a caller attempts a dependent operation, such as
/// an OAuth exchange. This grants no write authority. Command execution still
/// reloads the stream and checks the write precondition.
pub fn validate_command<C: Decider>(state: C::State, command: &C) -> Result<(), Failure<C>> {
    evaluate_decision(state, command).map(|_| ())
}

/// Why a recorded event could not be confirmed as the complete original decision.
#[derive(Debug, thiserror::Error)]
pub enum VerificationError<Decision, Type, Payload> {
    /// The predecessor state did not admit this decision.
    #[error("cannot reproduce the decision: {0}")]
    Decision(#[source] Decision),
    /// The domain event has no encodable type.
    #[error("cannot resolve event type: {0}")]
    EventType(#[source] Type),
    /// The event could not be encoded for comparison.
    #[error("cannot encode event payload: {0}")]
    Payload(#[source] Payload),
    /// The command produced a different event or more than one event.
    #[error("the recorded event does not match the full decision")]
    Mismatch,
}

type RecordedEventError<C> = VerificationError<
    Failure<C>,
    <<C as Decider>::Event as EventType>::Error,
    <<C as Decider>::Event as EventEncode>::Error,
>;

/// Confirms a single-event delivery against its predecessor without issuing a write.
/// The caller locates the event by command identity and verifies its preceding
/// revision. Matching a prefix of an atomic batch never confirms that batch.
pub fn verify_recorded_event<C>(before: C::State, command: &C, recorded: &Event) -> Result<(), RecordedEventError<C>>
where
    C: Decider,
    C::Event: EventType + EventEncode,
{
    let (_, events) = evaluate_decision(before, command).map_err(VerificationError::Decision)?;
    let [expected] = events.as_slice() else {
        return Err(VerificationError::Mismatch);
    };
    let event_type = expected.event_type().map_err(VerificationError::EventType)?;
    let content = expected.encode().map_err(VerificationError::Payload)?;
    if recorded.r#type != event_type || recorded.content != content {
        return Err(VerificationError::Mismatch);
    }
    Ok(())
}
