use std::time::Duration;

/// How much of a server's output is taken off a pipe at a time.
pub(super) const READ_CHUNK: usize = 8 * 1024;

/// How many chunks of a server's output may wait to be read before the pipe
/// is left unread, which is what makes the server wait.
pub(super) const OUTPUT_BACKLOG: usize = 16;

pub(super) const STDERR_DRAIN_BUDGET: Duration = Duration::from_millis(250);

/// How many writes to a child's standard input may wait behind the one in
/// flight before a further write is refused instead of queued.
pub(super) const INPUT_BACKLOG: usize = 64;

/// How many lifecycle requests may wait for the thread that owns the child.
pub(super) const LIFECYCLE_BACKLOG: usize = 8;
