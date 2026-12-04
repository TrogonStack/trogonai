//! Why a command run stopped, and how it is asked to stop.

use trogonai_harness_host::TerminationSource;

use crate::command_contract::CommandStatus;

mod constants;
use constants::FOREGROUND_SUPERVISOR_HANDOFF_MS;

/// Which process tree a termination signal is meant for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminationSignalScope {
    /// The command's process group.
    ProcessGroup,
    /// The foreground supervisor itself.
    Supervisor,
}

/// Which signal to send when ending a run.
///
/// [`Self::ForegroundSupervisorForce`] is what the native supervisor installs as `SIGUSR1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlannedSignal {
    /// Ask politely (`SIGTERM`).
    Terminate,
    /// Kill outright (`SIGKILL`).
    Kill,
    /// What a foreground supervisor listens for to force-end the session.
    ForegroundSupervisorForce,
}

/// Where and how hard to signal a run that should stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminationSignalPlan {
    /// Which tree the signal is aimed at.
    pub scope: TerminationSignalScope,
    /// Which signal to send.
    pub signal: PlannedSignal,
}

/// Whether a run ends through its group or through its supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TerminationProtocol {
    /// Signal the command's process group directly.
    #[default]
    ProcessGroup,
    /// A foreground supervisor owns the target; cooperative stops go to the
    /// group and forced stops go to the supervisor.
    ForegroundSupervisor,
}

/// How hard a stop should be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TerminationIntent {
    /// Ask first.
    #[default]
    Cooperative,
    /// Do not ask again.
    Force,
}

/// What output collection decided about why the run stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct CollectedOutput {
    /// Why collection ended before a natural exit.
    pub source: TerminationSource,
    /// Whether some output may still be on its way.
    pub output_incomplete: bool,
}

/// What a spawned process reported once collection and waiting settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CollectedTermination {
    /// Why the run stopped before reporting a status on its own.
    pub source: TerminationSource,
    /// How the command ended, as far as the runner could tell.
    pub status: CommandStatus,
    /// Whether some output may still be on its way.
    pub output_incomplete: bool,
}

impl CollectedTermination {
    /// A run whose wait authority never came up.
    #[must_use]
    pub const fn indeterminate_wait() -> Self {
        Self {
            source: TerminationSource::Natural,
            status: CommandStatus::Indeterminate,
            output_incomplete: false,
        }
    }
}

/// The deadline after which a foreground supervisor run reads as timed out even
/// if the ordinary deadline has not quite arrived.
///
/// A missing deadline stays missing; overflow saturates at [`i64::MAX`].
#[must_use]
pub const fn foreground_supervisor_fallback_deadline_ms(deadline_ms: Option<i64>) -> Option<i64> {
    let Some(deadline) = deadline_ms else {
        return None;
    };
    Some(deadline.saturating_add(FOREGROUND_SUPERVISOR_HANDOFF_MS))
}

/// What termination reason the run should carry as of `now_ms`.
///
/// For a foreground supervisor, the fallback deadline is checked first so a parent that is
/// still collecting output reads a timeout even while the supervisor is handing off.
/// Cancellation is read before the ordinary deadline, because somebody who asked for a stop is
/// owed that answer even if the clock also ran out while they were asking.
#[must_use]
pub const fn pending_termination_source(
    protocol: TerminationProtocol,
    cancel_requested: bool,
    deadline_ms: Option<i64>,
    now_ms: i64,
) -> TerminationSource {
    if matches!(protocol, TerminationProtocol::ForegroundSupervisor)
        && let Some(fallback_deadline_ms) = foreground_supervisor_fallback_deadline_ms(deadline_ms)
        && now_ms >= fallback_deadline_ms
    {
        return TerminationSource::TimedOut;
    }
    if cancel_requested {
        return TerminationSource::Cancelled;
    }
    match deadline_ms {
        Some(deadline) if now_ms >= deadline => TerminationSource::TimedOut,
        Some(_) | None => TerminationSource::Natural,
    }
}

/// Which signal to send for `protocol` and `intent`.
#[must_use]
pub const fn termination_signal_plan(
    protocol: TerminationProtocol,
    intent: TerminationIntent,
) -> TerminationSignalPlan {
    match protocol {
        TerminationProtocol::ProcessGroup => TerminationSignalPlan {
            scope: TerminationSignalScope::ProcessGroup,
            signal: match intent {
                TerminationIntent::Cooperative => PlannedSignal::Terminate,
                TerminationIntent::Force => PlannedSignal::Kill,
            },
        },
        TerminationProtocol::ForegroundSupervisor => match intent {
            TerminationIntent::Cooperative => TerminationSignalPlan {
                scope: TerminationSignalScope::ProcessGroup,
                signal: PlannedSignal::Terminate,
            },
            TerminationIntent::Force => TerminationSignalPlan {
                scope: TerminationSignalScope::Supervisor,
                signal: PlannedSignal::ForegroundSupervisorForce,
            },
        },
    }
}

#[cfg(test)]
mod tests;
