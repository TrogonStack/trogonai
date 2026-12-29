use super::*;
use trogonai_proto::board::tasks::v1::{ClaimMissed, ClaimWon};

fn apply(state: &TaskClaimState, transition: impl Into<Event>) -> Result<TaskClaimState, ClaimError> {
    let event = state.transition(&transition.into())?;
    state.clone().evolve(&event)
}

#[test]
fn one_request_can_retry_a_miss_and_has_one_terminal_winner() {
    let request = ClaimOpened {
        actor: "worker".into(),
        key: "next".into(),
        ..Default::default()
    };
    let first = ClaimPinned {
        attempt: 1,
        thread: "task".into(),
        ..Default::default()
    };
    let miss = ClaimMissed {
        attempt: 1,
        reason: "stale".into(),
    };
    let idle = apply(&TaskClaimState::Empty, request.clone()).unwrap();
    assert_eq!(apply(&idle, request.clone()), Err(ClaimError::AlreadyApplied));
    assert_eq!(
        apply(&idle, ClaimOpened { wait_ms: 1, ..request }),
        Err(ClaimError::KeyConflict)
    );
    let pinned = apply(&idle, first.clone()).unwrap();
    assert_eq!(apply(&pinned, first.clone()), Err(ClaimError::AlreadyApplied));
    let idle = apply(&pinned, miss).unwrap();
    assert!(!idle.is_terminal());
    assert_eq!(apply(&idle, first.clone()), Err(ClaimError::InvalidTransition));
    let second = ClaimPinned { attempt: 2, ..first };
    let pinned = apply(&idle, second.clone()).unwrap();
    let win = ClaimWon {
        attempt: 2,
        thread: second.thread,
    };
    assert_eq!(
        apply(
            &pinned,
            ClaimWon {
                attempt: 1,
                ..win.clone()
            }
        ),
        Err(ClaimError::InvalidTransition)
    );
    assert!(!pinned.is_terminal());
    let won = apply(&pinned, win.clone()).unwrap();
    assert!(won.is_terminal());
    assert_eq!(apply(&won, win), Err(ClaimError::AlreadyApplied));
    assert_eq!(
        apply(
            &won,
            ClaimPinned {
                attempt: 3,
                ..Default::default()
            }
        ),
        Err(ClaimError::InvalidTransition)
    );
}
