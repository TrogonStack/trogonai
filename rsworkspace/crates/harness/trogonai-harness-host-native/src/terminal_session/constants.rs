use std::time::Duration;

/// How much of the pty master is read at once.
pub(super) const READ_CHUNK_BYTES: usize = 4096;

/// How long the reader thread waits before retrying a read that answered
/// `EAGAIN`, mirroring [`crate::pty`]'s own retry on a nonblocking write.
pub(super) const NONBLOCKING_READ_RETRY: Duration = Duration::from_millis(1);

/// How often [`NativeTerminalHandle::close`] checks whether the command has
/// ended on its own before escalating.
pub(super) const CLOSE_POLL_INTERVAL: Duration = Duration::from_millis(10);

pub(super) const TRACKING_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// The most [`TerminalChild::close`] polls for a killed descendant to
/// actually exit after KILL, even when its caller's grace has expired,
/// before giving up and sending it another kill.
pub(super) const DESCENDANT_EXIT_GRACE: Duration = Duration::from_secs(2);
