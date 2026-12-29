#[derive(Debug, thiserror::Error)]
#[error("the schedule event stream ended")]
pub(super) struct EventStreamEndedError;
