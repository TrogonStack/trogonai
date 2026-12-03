use trogonai_harness_gateway::capabilities::CancelledError;

use super::*;

#[test]
fn a_turn_that_never_opened_because_it_was_cancelled_is_told_apart() {
    assert!(matches!(
        translate(TurnExecutionError::Opening(CancelledError)),
        NormalAgentError::Cancelled
    ));
}

#[test]
fn every_other_way_a_turn_can_fail_keeps_its_cause() {
    let failed = translate(TurnExecutionError::Unnamed);
    assert!(matches!(
        &failed,
        NormalAgentError::AgentExecutionFailed(cause) if matches!(**cause, TurnExecutionError::Unnamed)
    ));
    let source = std::error::Error::source(&failed)
        .and_then(|source| source.downcast_ref::<Box<TurnExecutionError>>())
        .map(|source| &**source);
    assert!(matches!(source, Some(TurnExecutionError::Unnamed)), "{failed:?}");
}
