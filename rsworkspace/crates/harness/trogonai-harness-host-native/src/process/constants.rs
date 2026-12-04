use std::time::Duration;

/// How often a command under a deadline is asked whether it has finished.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// How long capture keeps waiting for more output after a command finished
/// on its own.
///
/// Leftover output is already in the pipes and reads without waiting, so time spent reading it
/// never ends the drain. Only a detached daemon that kept a pipe open keeps the pipes from
/// reaching their end, and this bounds waiting on it.
pub const NATURAL_COMPLETION_WAIT: Duration = Duration::from_secs(1);

/// The most output capture reads after a command finished on its own.
///
/// A finished command leaves at most one pipe buffer per stream behind, and Linux lets a pipe
/// buffer grow to 1 MiB, so reading this much means the command's own output is done and a
/// detached process is still writing.
pub const NATURAL_COMPLETION_DRAIN_MAX_BYTES: usize = 2 * 1024 * 1024;

/// How long a read that finds nothing has to wait before the command's own
/// leftover output counts as read.
pub(super) const CAPTURE_STOP_POLL: Duration = Duration::from_millis(20);

/// How long output is still collected once a stopped command's group has been
/// killed.
pub(super) const TERMINATION_SETTLE: Duration = Duration::from_secs(5);

/// How much of a stream is read before it is reported.
///
/// The size of one read and nothing more. How much unbroken output a caller is
/// willing to be shown before a line ends is the caller's rule, not the
/// platform's, so it is not this number.
pub(super) const READ_CHUNK_BYTES: usize = 4096;
