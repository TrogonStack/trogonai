use trogonai_harness_gateway::capabilities::CancelledError;

use super::*;

#[test]
fn a_turn_that_never_opened_because_it_was_cancelled_is_told_apart() {
    assert_eq!(
        translate(TurnExecutionError::Opening(CancelledError)),
        NormalAgentError::Cancelled
    );
}

#[test]
fn every_other_way_a_turn_can_fail_is_one_execution_failure() {
    assert_eq!(
        translate(TurnExecutionError::Unnamed),
        NormalAgentError::AgentExecutionFailed
    );
}
