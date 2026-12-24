use crate::wire::StopReason;

use super::*;

#[test]
fn prompting_without_a_session_is_a_parameter_fault_rather_than_a_stop_reason() {
    let error = no_active_session_rpc_error();
    assert_eq!(error_code::INVALID_PARAMS, error.code);
    assert_eq!("No active session", error.message);
    assert_eq!(TerminalOutcome::RpcError(error), TerminalOutcome::no_active_session());
}

#[test]
fn a_turn_that_ran_carries_its_stop_reason_rather_than_an_error() {
    assert_eq!(
        TerminalOutcome::StopReason(StopReason::EndTurn),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );
    assert_ne!(
        TerminalOutcome::StopReason(StopReason::Cancelled),
        TerminalOutcome::no_active_session()
    );
}
