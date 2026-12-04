//! Constants for the `ask::subagent_host` module.

/// How long a held commit waits while a child session starts.
pub(super) const HELD_COMMIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
