//! Rules about what one `shell` call may carry.

use trogonai_harness_terminal::limits::{MAX_COMMAND_BYTES, MAX_WRITE_BYTES};
use trogonai_harness_tooling::managed_execution_contract::{
    DEFAULT_WAIT_CEILING_MS, MAX_WAIT_CEILING_MS, MAX_YIELD_TIME_MS,
};

use super::input::{Action, Input};

/// The wait a call keeps after decoding.
///
/// A run keeps what it asked for up to the interact ceiling, so the run can say
/// it waited less than that; [`run_yield_time`] applies the run's own cap.
pub(crate) fn bounded_yield_time(action: Action, requested_ms: u32) -> u32 {
    match action {
        Action::Run | Action::Interact => requested_ms.min(MAX_WAIT_CEILING_MS),
        Action::Stop => requested_ms,
    }
}

/// How long a run observes its command before it returns as running.
pub(crate) fn run_yield_time(requested_ms: u32) -> u32 {
    requested_ms.min(MAX_YIELD_TIME_MS)
}

/// Why a decoded call still cannot run, when anything is wrong.
#[must_use]
pub fn argument_problem(input: &Input) -> Option<&'static str> {
    match input.action {
        Action::Run => {
            let command = input.command.as_deref()?;
            if command.is_empty() || command.len() > MAX_COMMAND_BYTES {
                return Some("request.command must contain 1-65536 bytes.");
            }
            if input.timeout_ms == Some(0) {
                return Some("request.timeout_ms must be at least 1; choose the intended deadline.");
            }
            if input.profile.is_some() && input.shell.is_some() {
                return Some("Choose either request.profile or request.shell.");
            }
            if !input.tty && input.shell.is_some() {
                return Some("request.shell requires tty=true; choose the intended execution mode.");
            }
            if input.yield_time_ms > MAX_WAIT_CEILING_MS {
                return Some("request.yield_time_ms must be between 0 and 300000.");
            }
        }
        Action::Interact => {
            if input.yield_time_ms > MAX_WAIT_CEILING_MS {
                return Some("request.yield_time_ms must be between 0 and 300000.");
            }
            if let Some(chars) = input.chars.as_deref()
                && chars.len() > MAX_WRITE_BYTES
            {
                return Some("request.chars exceed 65536 bytes.");
            }
        }
        Action::Stop => {}
    }
    None
}

/// The observation window an interact call actually waits for.
///
/// Empty observations keep polling until at least the default wait ceiling; writes honour the
/// requested bound.
#[must_use]
pub fn effective_interact_yield_time(has_input: bool, requested_ms: u32) -> u32 {
    if !has_input {
        requested_ms.clamp(DEFAULT_WAIT_CEILING_MS, MAX_WAIT_CEILING_MS)
    } else {
        requested_ms.min(MAX_YIELD_TIME_MS)
    }
}

#[cfg(test)]
mod tests;
