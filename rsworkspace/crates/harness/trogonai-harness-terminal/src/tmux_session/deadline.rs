//! Deadlines a tmux launcher or capture process waits on a peer for.

use trogonai_harness_host::{Clock, Environment};

use crate::tmux_session::constants::TEST_DEADLINE_OVERRIDE_VAR;

/// A peer did not answer before its deadline passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the tmux peer did not answer before its deadline")]
pub struct TmuxPeerTimeoutError;

/// A point in monotonic time by which a peer must have answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerDeadline {
    expires_ms: i64,
}

impl PeerDeadline {
    /// A deadline `default_ms` from now, unless
    /// `TROGONAI_AGENT_TERMINAL_TEST_TMUX_DEADLINE_MS` names a shorter one.
    ///
    /// The override can only shorten a deadline, never lengthen it, and the
    /// result is floored at one millisecond so a deadline is never already
    /// expired the instant it is created.
    pub(crate) fn init(default_ms: i64, clock: &dyn Clock, environment: &dyn Environment) -> Self {
        let duration_ms = match environment.var(TEST_DEADLINE_OVERRIDE_VAR) {
            Some(text) => text.parse::<i64>().unwrap_or(default_ms).min(default_ms),
            None => default_ms,
        };
        Self {
            expires_ms: monotonic_millis(clock) + duration_ms.max(1),
        }
    }

    /// How many milliseconds remain, or [`TmuxPeerTimeoutError`] if none do.
    pub(crate) fn remaining(self, clock: &dyn Clock) -> Result<i64, TmuxPeerTimeoutError> {
        let remaining_ms = self.expires_ms - monotonic_millis(clock);
        if remaining_ms <= 0 {
            Err(TmuxPeerTimeoutError)
        } else {
            Ok(remaining_ms)
        }
    }
}

/// Where a launched shell is in the authenticated marker handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControlPhase {
    /// Waiting for the shell to report it is ready.
    AwaitingShell,
    /// The shell is ready; waiting for a command to start.
    ShellReady,
    /// A command has started.
    CommandStarted,
}

/// The deadlines that bound how long the launcher waits for the next marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MarkerReceptionDeadlines {
    phase_arrival: PeerDeadline,
}

impl MarkerReceptionDeadlines {
    /// A fresh set of deadlines, waiting for the shell to start.
    pub(crate) fn init(clock: &dyn Clock, environment: &dyn Environment) -> Self {
        Self {
            phase_arrival: PeerDeadline::init(super::MARKER_SHELL_START_DEADLINE_MS, clock, environment),
        }
    }

    /// The deadline by which the next connected frame must arrive.
    pub(crate) fn connected_frame(&self, clock: &dyn Clock, environment: &dyn Environment) -> PeerDeadline {
        PeerDeadline::init(super::MARKER_CONNECTED_FRAME_DEADLINE_MS, clock, environment)
    }

    /// Moves the phase-arrival deadline out when a marker advances the phase.
    ///
    /// A phase that did not change leaves the deadline untouched: the only
    /// transition the launcher ever asks about is from waiting on the shell to
    /// the shell being ready, so anything else is a caller error.
    pub(crate) fn update_after_marker(
        &mut self,
        previous_phase: ControlPhase,
        current_phase: ControlPhase,
        clock: &dyn Clock,
        environment: &dyn Environment,
    ) {
        if previous_phase == current_phase {
            return;
        }
        debug_assert_eq!(previous_phase, ControlPhase::AwaitingShell);
        debug_assert_eq!(current_phase, ControlPhase::ShellReady);
        self.phase_arrival = PeerDeadline::init(super::MARKER_COMMAND_ARRIVAL_DEADLINE_MS, clock, environment);
    }
}

fn monotonic_millis(clock: &dyn Clock) -> i64 {
    i64::try_from(clock.elapsed().as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests;
