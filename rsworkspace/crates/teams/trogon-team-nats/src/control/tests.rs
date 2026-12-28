use trogon_decider_runtime::Evolve;

use super::ControlError;
use super::action::{approval_turn, next_status, require_action, require_distinct_approver, require_turn_approval};
use super::aggregate::ControlAggregate;
use super::constants::{
    ACTIVE, APPROVE_DELIVERY, APPROVE_TURN_2, APPROVE_TURN_3, AWAITING_REVIEW, CANCEL, CANCELLED, PAUSE, PAUSED,
    REQUEST_REVIEW, RESUME,
};
use super::event::ControlEvent;

fn event(revision: u64, status: &str, action: &str, actor: &str, request: &str) -> ControlEvent {
    ControlEvent {
        revision,
        status: status.into(),
        action: action.into(),
        actor: actor.into(),
        reason: "operator review".into(),
        request_id: request.into(),
        at_unix_ms: 1,
    }
}

#[test]
fn review_actions_and_statuses_are_admitted() {
    assert_eq!(require_action(REQUEST_REVIEW), Ok(REQUEST_REVIEW));
    assert_eq!(require_action(APPROVE_DELIVERY), Ok(APPROVE_DELIVERY));
    assert_eq!(next_status(ACTIVE, REQUEST_REVIEW), Ok(AWAITING_REVIEW));
    assert_eq!(next_status(PAUSED, REQUEST_REVIEW), Ok(AWAITING_REVIEW));
    assert_eq!(next_status(AWAITING_REVIEW, APPROVE_DELIVERY), Ok(ACTIVE));
    assert_eq!(next_status(AWAITING_REVIEW, CANCEL), Ok(CANCELLED));
    assert_eq!(next_status(AWAITING_REVIEW, PAUSE), Err(ControlError::Invalid));
    assert_eq!(next_status(AWAITING_REVIEW, RESUME), Err(ControlError::Invalid));
    assert_eq!(next_status(ACTIVE, APPROVE_DELIVERY), Err(ControlError::Invalid));
    assert_eq!(
        require_distinct_approver(APPROVE_DELIVERY, "admin", Some("admin")),
        Err(ControlError::Conflict)
    );
    assert_eq!(
        require_distinct_approver(APPROVE_DELIVERY, "reviewer", Some("admin")),
        Ok(())
    );
    assert_eq!(
        require_distinct_approver(APPROVE_DELIVERY, "reviewer", None),
        Err(ControlError::Invalid)
    );
    assert_eq!(
        require_distinct_approver(REQUEST_REVIEW, "admin", Some("admin")),
        Ok(())
    );
}

#[test]
fn turn_approvals_stay_active_and_are_monotonic() {
    assert_eq!(require_action(APPROVE_TURN_2), Ok(APPROVE_TURN_2));
    assert_eq!(require_action(APPROVE_TURN_3), Ok(APPROVE_TURN_3));
    assert_eq!(approval_turn(APPROVE_TURN_2), Some(2));
    assert_eq!(approval_turn(APPROVE_TURN_3), Some(3));
    assert_eq!(approval_turn(APPROVE_DELIVERY), None);
    assert_eq!(next_status(ACTIVE, APPROVE_TURN_2), Ok(ACTIVE));
    assert_eq!(next_status(ACTIVE, APPROVE_TURN_3), Ok(ACTIVE));
    assert_eq!(next_status(PAUSED, APPROVE_TURN_2), Err(ControlError::Invalid));
    assert_eq!(next_status(AWAITING_REVIEW, APPROVE_TURN_3), Err(ControlError::Invalid));
    assert_eq!(require_turn_approval(None, 2), Ok(()));
    assert_eq!(require_turn_approval(None, 3), Ok(()));
    assert_eq!(require_turn_approval(Some(2), 3), Ok(()));
    assert_eq!(require_turn_approval(Some(2), 2), Err(ControlError::Conflict));
    assert_eq!(require_turn_approval(Some(3), 2), Err(ControlError::Conflict));
    assert_eq!(require_turn_approval(Some(3), 3), Err(ControlError::Conflict));
    assert_eq!(
        require_distinct_approver(APPROVE_TURN_2, "admin", Some("admin")),
        Ok(())
    );
}

#[test]
fn replay_requires_a_second_administrator_and_records_both_actors() -> Result<(), ControlError> {
    let requested = event(2, AWAITING_REVIEW, REQUEST_REVIEW, "admin", "req-1");
    let state = ControlAggregate::default().evolve(&requested)?;
    assert_eq!(state.status, AWAITING_REVIEW);
    assert_eq!(state.review_requester(), Some("admin"));
    assert_eq!(state.history.len(), 1);

    let same_actor = event(3, ACTIVE, APPROVE_DELIVERY, "admin", "req-2");
    assert_eq!(state.clone().evolve(&same_actor), Err(ControlError::Invalid));
    assert!(!state.decisions.contains_key("req-2"));

    let approved = event(3, ACTIVE, APPROVE_DELIVERY, "reviewer", "req-2");
    let state = state.evolve(&approved)?;
    assert_eq!(state.status, ACTIVE);
    assert_eq!(state.revision, 3);
    assert_eq!(state.approved_turn, None);
    assert_eq!(
        state
            .history
            .iter()
            .map(|decision| (decision.action.as_str(), decision.actor_id.as_str()))
            .collect::<Vec<_>>(),
        vec![(REQUEST_REVIEW, "admin"), (APPROVE_DELIVERY, "reviewer")]
    );
    Ok(())
}

#[test]
fn replay_records_turn_approvals_and_rejects_non_increasing_ones() -> Result<(), ControlError> {
    let approved_two = event(2, ACTIVE, APPROVE_TURN_2, "admin", "turn-2");
    let state = ControlAggregate::default().evolve(&approved_two)?;
    assert_eq!(state.status, ACTIVE);
    assert_eq!(state.approved_turn, Some(2));
    assert_eq!(state.view().approved_turn, Some(2));

    assert_eq!(
        state
            .clone()
            .evolve(&event(3, ACTIVE, APPROVE_TURN_2, "admin", "turn-2-again")),
        Err(ControlError::Invalid)
    );
    assert_eq!(
        ControlAggregate::default()
            .evolve(&event(2, ACTIVE, APPROVE_TURN_3, "admin", "turn-3-first"))?
            .evolve(&event(3, ACTIVE, APPROVE_TURN_2, "admin", "turn-2-late")),
        Err(ControlError::Invalid)
    );

    let state = state.evolve(&event(3, ACTIVE, APPROVE_TURN_3, "other", "turn-3"))?;
    assert_eq!(state.status, ACTIVE);
    assert_eq!(state.revision, 3);
    assert_eq!(state.approved_turn, Some(3));
    assert_eq!(
        state
            .history
            .iter()
            .map(|decision| decision.action.as_str())
            .collect::<Vec<_>>(),
        vec![APPROVE_TURN_2, APPROVE_TURN_3]
    );

    let skipped = ControlAggregate::default().evolve(&event(2, ACTIVE, APPROVE_TURN_3, "admin", "skip-to-3"))?;
    assert_eq!(skipped.approved_turn, Some(3));
    assert_eq!(skipped.status, ACTIVE);
    Ok(())
}

#[test]
fn replay_rejects_pause_or_resume_while_awaiting_review_but_allows_cancel() -> Result<(), ControlError> {
    let paused = event(2, PAUSED, PAUSE, "admin", "pause-1");
    let requested = event(3, AWAITING_REVIEW, REQUEST_REVIEW, "admin", "req-1");
    let state = ControlAggregate::default()
        .evolve(&paused)
        .and_then(|state| state.evolve(&requested))?;

    assert_eq!(
        state.clone().evolve(&event(4, ACTIVE, RESUME, "admin", "resume-1")),
        Err(ControlError::Invalid)
    );
    assert_eq!(
        state.clone().evolve(&event(4, PAUSED, PAUSE, "admin", "pause-2")),
        Err(ControlError::Invalid)
    );

    let cancelled = event(4, CANCELLED, CANCEL, "admin", "cancel-1");
    let state = state.evolve(&cancelled)?;
    assert_eq!(state.status, CANCELLED);
    assert_eq!(state.revision, 4);
    Ok(())
}

#[test]
fn retirement_keeps_the_displaced_decision_reachable() -> Result<(), ControlError> {
    let prior = super::ControlHistoryPage {
        decisions: (2..=21)
            .rev()
            .map(|revision| super::ControlDecision {
                revision,
                action: if revision % 2 == 0 { PAUSE.into() } else { RESUME.into() },
                actor_id: "admin".into(),
                reason: "operator review".into(),
                timestamp_ms: revision,
            })
            .collect(),
        next_before_revision: 0,
    };
    let mut retirement = super::ControlDecision {
        revision: 22,
        action: "retire".into(),
        actor_id: "admin".into(),
        reason: "external effects checked".into(),
        timestamp_ms: 22,
    };
    let latest = prior.clone().with_retirement(retirement.clone(), None)?;
    assert_eq!(latest.decisions.len(), 20);
    assert_eq!(latest.decisions.first(), Some(&retirement));
    assert_eq!(latest.next_before_revision, 3);
    assert_eq!(prior.clone().with_retirement(retirement.clone(), Some(22))?, prior);
    retirement.revision = 23;
    assert_eq!(prior.with_retirement(retirement, None), Err(ControlError::Invalid));
    Ok(())
}
