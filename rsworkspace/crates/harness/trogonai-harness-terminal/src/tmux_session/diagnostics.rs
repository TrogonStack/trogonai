//! The trace line one tmux backend's checked cleanup writes when it fails.

use std::sync::Arc;

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;

/// Records that a checked cleanup step failed for a tmux backend.
///
/// `logCleanupFailure`: `stage` names which cleanup step failed (`"kill"`,
/// `"absence"`, `"artifacts"` or `"socket"`), and `error` is whatever that
/// step returned.
pub(crate) fn log_cleanup_failure(
    tracer: &Arc<Tracer>,
    backend_identity: &str,
    stage: &str,
    error: &dyn std::fmt::Display,
) {
    trace_log!(
        tracer,
        "terminal_host",
        "checked tmux cleanup failed backend={backend_identity} stage={stage} err={error}"
    );
}

#[cfg(test)]
mod tests;
