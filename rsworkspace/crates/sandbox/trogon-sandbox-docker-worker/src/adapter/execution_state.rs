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
        family: Vec<FamilyMember>,
        stdin: Option<StdinHandle>,
        task: Option<Arc<CommandTask>>,
        stdin_task: Option<Arc<CommandTask>>,
        /// Why it is not known whether the command ended. A confirmed exit settles it for good.
        uncertainty: Option<String>,
        /// Why the collector ended without recording the output.
        collector_error: Option<String>,
        /// Set once the engine confirms the exec exited while the collector still owns its output.
        exit: Option<ConfirmedExit>,
        /// A family scan discovered more live members than the execution can track: a survivor may be
        /// untracked, so an empty tracked family must not be read as the whole tree ending.
        family_overflow: bool,
    },
    Completed {
        lease_id: LeaseId,
        exec_id: Option<String>,
        container_id: String,
        family: Vec<FamilyMember>,
        /// Carried over from the running state: a family that overflowed the tracking bound keeps
        /// an untracked survivor possible even after the exec recorded its output.
        family_overflow: bool,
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

    pub(super) fn container_id(&self) -> &str {
        match self {
            Self::Running { container_id, .. } | Self::Completed { container_id, .. } => container_id,
        }
    }

    /// The engine exec that carries the command, once its launch recorded one.
    pub(super) fn exec_id(&self) -> Option<&str> {
        match self {
            Self::Running { exec_id, .. } | Self::Completed { exec_id, .. } => exec_id.as_deref(),
        }
    }

    /// Whether a family scan discovered more live members than the execution can track, so an
    /// empty tracked family must not be read as the whole tree ending.
    pub(super) fn family_overflow(&self) -> bool {
        match self {
            Self::Running { family_overflow, .. } | Self::Completed { family_overflow, .. } => *family_overflow,
        }
    }

    /// Records that a family scan discovered more live members than the execution can track.
    pub(super) fn set_family_overflow(&mut self) {
        match self {
            Self::Running { family_overflow, .. } | Self::Completed { family_overflow, .. } => {
                *family_overflow = true;
            }
        }
    }

    /// Processes of the command that a signal scan last saw alive, including
    /// descendants whose environment no longer carries the execution marker.
    pub(super) fn family(&self) -> &[FamilyMember] {
        match self {
            Self::Running { family, .. } | Self::Completed { family, .. } => family,
        }
    }

    pub(super) fn set_family(&mut self, members: Vec<FamilyMember>) {
        match self {
            Self::Running { family, .. } | Self::Completed { family, .. } => *family = members,
        }
    }
}
