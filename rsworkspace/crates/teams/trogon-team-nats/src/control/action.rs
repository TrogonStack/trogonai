use super::ControlError;

pub(crate) const PAUSE: &str = "pause";
pub(crate) const RESUME: &str = "resume";
pub(crate) const CANCEL: &str = "cancel";

pub(crate) const ACTIVE: &str = "active";
pub(crate) const PAUSED: &str = "paused";
pub(crate) const CANCELLED: &str = "cancelled";

pub(crate) fn next_status(current: &str, action: &str) -> Result<&'static str, ControlError> {
    match (current, action) {
        (ACTIVE, PAUSE) => Ok(PAUSED),
        (PAUSED, RESUME) => Ok(ACTIVE),
        (ACTIVE | PAUSED, CANCEL) => Ok(CANCELLED),
        _ => Err(ControlError::Invalid),
    }
}

pub(crate) fn require_action(action: &str) -> Result<&str, ControlError> {
    match action {
        PAUSE | RESUME | CANCEL => Ok(action),
        _ => Err(ControlError::Invalid),
    }
}
