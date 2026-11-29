//! Which configured servers connect, and when.

use crate::contract::WorkspaceAdmission;

/// The point in startup a connection decision is being made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Connect everything now.
    All,
    /// The eager half of the Ask surface's startup.
    AskStartup,
    /// The half that runs once the surface is already usable.
    AskDeferred,
    /// ACP session startup: connect everything the session admitted.
    AcpStartup,
}

/// What happens to one configured server in one phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Connect during this phase.
    Connect,
    /// Leave it for a later phase.
    Deferred,
    /// Never connect it.
    Disabled,
}

/// Decides whether one configured server connects during `phase`.
#[must_use]
pub const fn decide(
    enabled: bool,
    required: bool,
    workspace_admission: Option<WorkspaceAdmission>,
    phase: Phase,
) -> Decision {
    if !enabled {
        return Decision::Disabled;
    }
    if let Some(admission) = workspace_admission {
        return match admission {
            WorkspaceAdmission::Rejected | WorkspaceAdmission::Pending => Decision::Disabled,
            WorkspaceAdmission::Approved => match phase {
                Phase::All | Phase::AskStartup | Phase::AcpStartup => Decision::Connect,
                Phase::AskDeferred => Decision::Deferred,
            },
        };
    }
    match phase {
        Phase::All | Phase::AcpStartup => Decision::Connect,
        Phase::AskStartup => {
            if required {
                Decision::Connect
            } else {
                Decision::Deferred
            }
        }
        Phase::AskDeferred => {
            if required {
                Decision::Deferred
            } else {
                Decision::Connect
            }
        }
    }
}

#[cfg(test)]
mod tests;
