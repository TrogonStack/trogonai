//! Host capabilities shared by command-line operations.
//!
//! Clock, timer, cancellation, and tracing travel together so every operation uses one consistent
//! host context.

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Timer};

/// The clock, timer, cancellation token and trace sink one run shares.
pub struct HostContext<'a> {
    /// Time, shared with whatever else in the run reads it.
    pub clock: &'a dyn Clock,
    /// How a wait for a lock is timed out.
    pub timer: &'a dyn Timer,
    /// Whether the run has been asked to stop.
    pub cancel: &'a CancelToken,
    /// Where diagnostic trace lines go.
    pub tracer: &'a Tracer,
}
