use super::*;

/// State of a detached command execution started via
/// [`DockerWorkerProvider::run_command_for_lease_detached`], tracked so a
/// later `poll_command` request can retrieve it. Every request that names an
/// execution is scoped by `lease_id`: a lease that does not own it sees the
/// same answer as for an unknown execution.
#[derive(Clone)]
pub(super) enum ExecutionState {
    Running {
        lease_id: LeaseId,
        exec_id: Option<String>,
        container_id: String,
        stdin: Option<StdinHandle>,
        task: Option<Arc<CommandTask>>,
        stdin_task: Option<Arc<CommandTask>>,
        /// Why it is not known whether the command ended. A confirmed exit settles it for good.
        uncertainty: Option<String>,
        /// Why the collector ended without recording the output.
        collector_error: Option<String>,
        /// Set once the engine confirms the exec exited while the collector still owns its output.
        exit: Option<ConfirmedExit>,
    },
    Completed {
        lease_id: LeaseId,
        output: CommandOutput,
    },
}

/// An exit the engine confirmed before the collector recorded the output.
#[derive(Clone, Copy)]
pub(super) struct ConfirmedExit {
    pub(super) exit_code: i32,
    /// Until when a poll waits for the collector instead of answering without its output.
    pub(super) settle_by: tokio::time::Instant,
}

impl ExecutionState {
    pub(super) fn lease_id(&self) -> &LeaseId {
        match self {
            Self::Running { lease_id, .. } | Self::Completed { lease_id, .. } => lease_id,
        }
    }

    /// The exit code once the command has ended, whether or not its output is collected yet.
    pub(super) fn exit_code(&self) -> Option<i32> {
        match self {
            Self::Running { exit, .. } => exit.map(|exit| exit.exit_code),
            Self::Completed { output, .. } => Some(output.exit_code),
        }
    }
}
