use std::time::Duration;

// The main process exiting also kills the relay's exec session, so the relay
// can report failure a poll tick before `try_wait` sees that same exit.
pub(super) const RELAY_FAILURE_GRACE: Duration = Duration::from_millis(500);
