/// The dispatcher has stopped, so it accepts no more records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the dispatcher has stopped")]
pub struct DispatcherStoppedError;
