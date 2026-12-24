//! Recovery predicates: pure judgments made while reconciling a session
//! after a crash, with no I/O of their own.

use trogonai_harness_host::ProcessId;
use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_tooling::DeliverySummary;
use trogonai_harness_types::ProcessInstanceToken;
use trogonai_harness_types::process_token::TokenMatch;

/// Whether a graceful close has to fall back to force-closing, because the
/// descendant tree it signalled was never confirmed complete.
pub(crate) const fn force_close_signal_incomplete(tree_complete: Option<bool>) -> bool {
    !matches!(tree_complete, Some(true))
}

/// What came of signalling a session's own shell process group.
///
/// Three answers rather than two, because a group that is already gone has nothing left to
/// signal and so leaves the job done, where a group that refused the signal leaves it
/// unfinished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ProcessGroupDelivery {
    /// It took the signal.
    Delivered,
    /// There was nothing there to take it.
    Missing,
    /// It was there and did not take it.
    Failed,
}

/// Whether a graceful close's signal to a session's descendants is done:
/// every descendant that should have taken the signal did, and the shell's
/// own process group either took it or was already gone.
pub(crate) const fn terminal_signal_completed(descendants: DeliverySummary, shell_group: ProcessGroupDelivery) -> bool {
    !descendants.incomplete && !matches!(shell_group, ProcessGroupDelivery::Failed)
}

/// The process a graceful close last saw as the session's own, found again
/// before that close is allowed to signal it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct SignalTarget {
    /// The process id it ran under.
    pub(crate) pid: ProcessId,
    /// The run it named, at the moment this target was captured.
    pub(crate) token: ProcessInstanceToken,
}

/// Whether `target` still names the run it did when it was captured, as
/// `processes` sees things now.
pub(crate) fn matches_signal_target(processes: &dyn BackgroundProcesses, target: &SignalTarget) -> bool {
    processes.match_token(&target.pid.to_string(), &target.token) == TokenMatch::Matched
}

#[cfg(test)]
mod tests;
