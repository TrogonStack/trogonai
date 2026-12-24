use futures_executor::block_on;

use super::*;

fn request() -> PromptRequest {
    PromptRequest {
        input: Default::default(),
        id: Some(RequestId::Integer(7)),
        params: None,
        mode: ModeId::new("inspect").expect("valid mode id"),
        permission_mode: PermissionMode::Ask,
    }
}

#[test]
fn the_null_handler_says_it_is_unsupported() {
    let mut state = crate::fixture::server_state();
    state.active_session = Some(crate::fixture::active_session());
    let handles = state.prompt_handles().expect("a session to run in");

    let outcome = block_on(NoPromptHandler.handle_prompt(handles, request()));

    assert_eq!(outcome, Err(PromptError::Unsupported));
}

#[test]
fn a_connection_without_a_session_has_nothing_to_hand_a_turn() {
    let state = crate::fixture::server_state();

    assert!(state.prompt_handles().is_none());
}

#[test]
fn a_handler_failure_is_published_as_an_internal_error() {
    let outcome = TerminalOutcome::from_failure(&PromptError::Unsupported);

    assert_eq!(
        outcome,
        TerminalOutcome::RpcError(RpcError::new(
            error_code::INTERNAL_ERROR,
            "prompt handling is not available"
        ))
    );
}
