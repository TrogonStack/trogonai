//! Constants for the `ask::question_asker` module.

/// How long the wait between polls of the turn cancel token is.
///
/// Matches `crate::ask::bridge::ASK_ABANDONMENT_POLL_INTERVAL`: a person
/// answering a question is not on a deadline, but a stop request should still
/// land within one tick of it.
pub(super) const CANCEL_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);
