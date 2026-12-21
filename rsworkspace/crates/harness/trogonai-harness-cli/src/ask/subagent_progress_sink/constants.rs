//! Constants for the `ask::subagent_progress_sink` module.

/// How many subagent work requests one bound call may have waiting for its executor before a further request is refused as unserved.
pub(super) const WORK_QUEUE_CAPACITY: usize = 1024;
