//! Where a connection, and one write on it, has got to.

use trogonai_harness_host::{Clock, Timer};

/// What a connection needs from the host to measure and wait.
///
/// Nothing in the core owns a runtime, so a connection cannot sleep on its own:
/// it borrows the host's clock to read deadlines against and its timer to wait
/// between looks at a flag nothing signals.
#[derive(Clone, Copy)]
pub struct Seams<'call> {
    /// Reads the time every deadline is measured against.
    pub clock: &'call dyn Clock,
    /// Waits between looks at a flag nothing signals.
    pub timer: &'call dyn Timer,
}

impl std::fmt::Debug for Seams<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Seams").finish_non_exhaustive()
    }
}

/// Where the connection as a whole has got to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ConnectionState {
    /// It is up and requests may be made on it.
    #[default]
    Running,
    /// It is being taken down and no new request may join it.
    Stopping,
    /// It broke, and everything on it fails from here.
    Failed,
    /// It is down.
    Stopped,
}

/// How far a request's own bytes got before something interrupted them.
///
/// The distinction is what decides whether the connection survives: a write
/// that never started leaves the server's pipe exactly as it found it, while a
/// write that stopped partway has left half a frame in it, and the only honest
/// thing to do with a pipe in that state is to drop it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WritePhase {
    /// Nothing has been written; the pipe is untouched.
    #[default]
    Waiting,
    /// Bytes have gone out and the frame is not finished.
    Writing,
    /// The whole frame reached the pipe.
    Committed,
}
