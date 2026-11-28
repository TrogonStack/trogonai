use trogon_sandbox_contract::LeaseError;

use super::*;

#[test]
fn a_denied_poll_keeps_its_reason() {
    let reason = LeaseError::Unauthorized { reason: "nope".into() };
    assert_eq!(
        exit_state(PollCommandResponse::Denied(reason.clone())),
        ExitState::Denied(Box::new(reason))
    );
    assert_eq!(exit_state(PollCommandResponse::NotFound), ExitState::Exited(None));
    assert_eq!(exit_state(PollCommandResponse::Running), ExitState::Running);
}
