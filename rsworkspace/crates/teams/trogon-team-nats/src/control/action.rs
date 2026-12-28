use super::ControlError;

use super::constants::{
    ACTIVE, APPROVE_DELIVERY, AWAITING_REVIEW, CANCEL, CANCELLED, PAUSE, PAUSED, REQUEST_REVIEW, RESUME,
};

pub(crate) fn next_status(current: &str, action: &str) -> Result<&'static str, ControlError> {
    match (current, action) {
        (ACTIVE, PAUSE) => Ok(PAUSED),
        (PAUSED, RESUME) => Ok(ACTIVE),
        (ACTIVE | PAUSED, REQUEST_REVIEW) => Ok(AWAITING_REVIEW),
        (AWAITING_REVIEW, APPROVE_DELIVERY) => Ok(ACTIVE),
        (ACTIVE | PAUSED | AWAITING_REVIEW, CANCEL) => Ok(CANCELLED),
        _ => Err(ControlError::Invalid),
    }
}

pub(crate) fn require_action(action: &str) -> Result<&str, ControlError> {
    match action {
        PAUSE | RESUME | CANCEL | REQUEST_REVIEW | APPROVE_DELIVERY => Ok(action),
        _ => Err(ControlError::Invalid),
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
