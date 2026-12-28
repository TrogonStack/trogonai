use super::ControlError;

use super::constants::{
    ACTIVE, APPROVE_DELIVERY, APPROVE_TURN_2, APPROVE_TURN_3, AWAITING_REVIEW, CANCEL, CANCELLED, PAUSE, PAUSED,
    REQUEST_REVIEW, RESUME,
};

pub(crate) fn next_status(current: &str, action: &str) -> Result<&'static str, ControlError> {
    match (current, action) {
        (ACTIVE, PAUSE) => Ok(PAUSED),
        (PAUSED, RESUME) => Ok(ACTIVE),
        (ACTIVE | PAUSED, REQUEST_REVIEW) => Ok(AWAITING_REVIEW),
        (AWAITING_REVIEW, APPROVE_DELIVERY) => Ok(ACTIVE),
        (ACTIVE, APPROVE_TURN_2 | APPROVE_TURN_3) => Ok(ACTIVE),
        (ACTIVE | PAUSED | AWAITING_REVIEW, CANCEL) => Ok(CANCELLED),
        _ => Err(ControlError::Invalid),
    }
}

pub(crate) fn require_action(action: &str) -> Result<&str, ControlError> {
    match action {
        PAUSE | RESUME | CANCEL | REQUEST_REVIEW | APPROVE_DELIVERY | APPROVE_TURN_2 | APPROVE_TURN_3 => Ok(action),
        _ => Err(ControlError::Invalid),
    }
}

/// Turn number authorized by `approve_turn_2` / `approve_turn_3`, if any.
pub(crate) fn approval_turn(action: &str) -> Option<u32> {
    match action {
        APPROVE_TURN_2 => Some(2),
        APPROVE_TURN_3 => Some(3),
        _ => None,
    }
}

/// Each turn approval is at most once, and later approvals must strictly increase.
pub(crate) fn require_turn_approval(current: Option<u32>, next: u32) -> Result<(), ControlError> {
    match current {
        Some(approved) if next <= approved => Err(ControlError::Conflict),
        _ => Ok(()),
    }
}

/// Second administrator must differ from the latest `request_review` actor.
pub(crate) fn require_distinct_approver(
    action: &str,
    actor: &str,
    latest_request_review_actor: Option<&str>,
) -> Result<(), ControlError> {
    if action != APPROVE_DELIVERY {
        return Ok(());
    }
    match latest_request_review_actor {
        Some(requester) if requester == actor => Err(ControlError::Conflict),
        Some(_) => Ok(()),
        None => Err(ControlError::Invalid),
    }
}
