use std::time::Duration;

/// How long Board waits for the worker running a task to answer a probe.
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long Board keeps listening after the first reply, so a second
/// process answering for the same run is caught rather than ignored.
pub(super) const SECOND_REPLY_WINDOW: Duration = Duration::from_millis(200);

/// Replies past this many are not read; more than one already fails.
pub(super) const MAX_REPLIES: usize = 4;
