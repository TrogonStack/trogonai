//! Where a driven session's future goes once something hands one back.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use trogonai_harness_host::TerminalHandle;
use trogonai_harness_types::SessionId;

/// Accepts one more future a host must drive to completion, alongside
/// everything else it is already running.
///
/// A registry depends on this trait alone, never on the host module that
/// implements it: the seam exists so `start`/`recover_tmux` can hand off a
/// launched session's driving future without knowing who polls it.
pub trait SessionDriver<'host> {
    /// Queues `future` to be polled the next time this host's own task set
    /// is polled.
    ///
    /// Queuing is synchronous and never awaits: a caller handing off a
    /// session while still holding an async lock never has to hold it
    /// across an await point just to do so.
    fn drive(&self, future: Pin<Box<dyn Future<Output = ()> + 'host>>);

    /// Retains native control independently of request and session locks.
    fn own_terminal(&self, _session: &SessionId, _handle: Arc<dyn TerminalHandle>) {}

    /// Releases only the control receipt belonging to this completed drive.
    fn release_terminal(&self, _session: &SessionId, _handle: &Arc<dyn TerminalHandle>) {}
}

#[cfg(test)]
pub(crate) mod tests;
