use std::time::Duration;

/// How long a signalled tree is given to exit before it is killed outright.
pub(super) const TERMINATION_GRACE: Duration = Duration::from_millis(250);

/// How often a signalled tree is looked at again.
pub(super) const TREE_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// The most of `ps` output that is read looking for a process tree.
pub(super) const PROCESS_TABLE_LIMIT: usize = 1024 * 1024;
