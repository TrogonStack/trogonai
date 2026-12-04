use super::*;
use trogonai_harness_mcp::menu_state::{Action, apply};

fn asking(action: Action) -> State {
    let mut state = State::default();
    let _ = apply(&mut state, Event::Open(1));
    let _ = apply(&mut state, Event::ShowDetails);
    let _ = apply(&mut state, Event::ShowConfirmation(action));
    state
}

#[test]
fn the_arrows_answer_a_question_asked_on_its_row() {
    let mut state = asking(Action::Remove);
    let right = confirmation_event(&state, McpConfirmationKey::Right).unwrap();
    let _ = apply(&mut state, right);
    assert_eq!(state.confirmation_answer, ConfirmationAnswer::No);
    let enter = confirmation_event(&state, McpConfirmationKey::Enter).unwrap();
    assert_eq!(apply(&mut state, enter), None);
    assert_eq!(state.screen, Screen::Details);
    let mut again = asking(Action::TrustReject);
    let right = confirmation_event(&again, McpConfirmationKey::Right).unwrap();
    let _ = apply(&mut again, right);
    let left = confirmation_event(&again, McpConfirmationKey::Left).unwrap();
    let _ = apply(&mut again, left);
    assert_eq!(again.confirmation_answer, ConfirmationAnswer::Yes);
}

#[test]
fn an_approval_takes_only_enter() {
    let state = asking(Action::TrustApproveAll);
    assert_eq!(confirmation_event(&state, McpConfirmationKey::Right), None);
    assert_eq!(confirmation_event(&state, McpConfirmationKey::Left), None);
    assert_eq!(
        confirmation_event(&state, McpConfirmationKey::Enter),
        Some(Event::AcceptConfirmation)
    );
}

#[test]
fn no_key_answers_when_no_question_is_open() {
    let mut state = State::default();
    let _ = apply(&mut state, Event::Open(1));
    assert_eq!(confirmation_event(&state, McpConfirmationKey::Enter), None);
}

#[test]
fn only_rejecting_or_resetting_project_mcp_trust_reduces_authority() {
    assert!(action_reduces_authority(McpMenuAction::TrustReject));
    assert!(action_reduces_authority(McpMenuAction::TrustReset));
    assert!(!action_reduces_authority(McpMenuAction::TrustApprove));
    assert!(!action_reduces_authority(McpMenuAction::TrustApproveAll));
}
