//! Constants of this module.

use std::time::Duration;

pub(crate) const TRACE_SCOPE: &str = "acp";

/// How long a session load waits for a held commit before giving up on it.
pub(crate) const HELD_COMMIT_WAIT: Duration = Duration::from_millis(2000);
