//! Parses process-init arguments into an [`InteractiveLaunch`] and drives the
//! cooperative interactive lifecycle instead of the blocking native input loop.

use std::rc::Rc;

use trogonai_harness_commands::TOP_LEVEL_REGISTRY;
use trogonai_harness_core::app::{AppliedInteractiveLaunch, LaunchResumeTarget};

use crate::interactive_entry::{
    InteractiveApplication, InteractiveDeps, InteractiveInitError, run_interactive_cooperative_with_deps,
};
use trogonai_harness_cli::entry::RunOutcome;
use trogonai_harness_cli::surface::parse::{
    InteractiveLaunch, InteractiveLaunchParseResult, ResumeTarget, parse_interactive_launch,
};

/// Why the WASM terminal entry refused to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmTerminalError<E> {
    /// Process arguments were malformed.
    InvalidArguments,
    /// Process arguments did not parse as an interactive launch.
    InteractiveLaunchRequired,
    /// Interactive initialization or execution failed.
    Interactive(E),
    /// The cooperative lifecycle requested a non-zero process exit.
    Exited(u8),
}

impl<E: std::fmt::Display> std::fmt::Display for WasmTerminalError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidArguments => formatter.write_str("invalid wasm terminal arguments"),
            Self::InteractiveLaunchRequired => formatter.write_str("wasm terminal requires an interactive launch"),
            Self::Interactive(error) => write!(formatter, "{error}"),
            Self::Exited(code) => write!(formatter, "wasm terminal exited with status {code}"),
        }
    }
}

/// Parses `argv` (excluding argv0) and runs the cooperative interactive lifecycle.
///
/// # Errors
///
/// Returns [`WasmTerminalError::InvalidArguments`] when argument parsing fails,
/// [`WasmTerminalError::InteractiveLaunchRequired`] when arguments select
/// a non-interactive command, [`WasmTerminalError::Exited`] when the lifecycle
/// requests a non-zero exit, or the underlying interactive error.
pub fn run_from_args<A, F>(
    args: &[String],
    deps: &InteractiveDeps<A>,
    initialize: F,
) -> Result<(), WasmTerminalError<A::Error>>
where
    A: InteractiveApplication,
    F: FnOnce(&mut InteractiveLaunch) -> Result<A, InteractiveInitError<A::Error>>,
{
    let parsed = parse_interactive_launch(args, TOP_LEVEL_REGISTRY).map_err(|_| WasmTerminalError::InvalidArguments)?;
    let mut launch = match parsed {
        InteractiveLaunchParseResult::Interactive(launch) => launch,
        InteractiveLaunchParseResult::NonInteractive(_) => {
            return Err(WasmTerminalError::InteractiveLaunchRequired);
        }
    };
    match run_interactive_cooperative_with_deps(&mut launch, deps, initialize)
        .map_err(WasmTerminalError::Interactive)?
    {
        RunOutcome::Returned | RunOutcome::Exit(0) => Ok(()),
        RunOutcome::Exit(code) => Err(WasmTerminalError::Exited(code)),
    }
}

/// Converts a parsed interactive launch into the core composition shape.
#[must_use]
pub fn applied_launch(launch: &InteractiveLaunch) -> AppliedInteractiveLaunch {
    AppliedInteractiveLaunch {
        requested_resume: launch.requested_resume.as_ref().map(|target| match target {
            ResumeTarget::Pick => LaunchResumeTarget::Pick,
            ResumeTarget::Last => LaunchResumeTarget::Last,
            ResumeTarget::Id(id) => LaunchResumeTarget::Id(id.clone()),
        }),
        upgrade_relaunch: launch.upgrade_relaunch,
        record_requested: launch.record_requested,
        additional_directories: launch.modifiers.additional_directories.clone(),
        saved_directories_suppressed: launch.modifiers.saved_directories_suppressed,
        provider_named: launch.modifiers.provider_override.is_some(),
    }
}

/// Builds interactive deps suitable for cooperative WASM hosts that supply
/// writers through the application itself.
#[must_use]
pub fn cooperative_deps<A>() -> InteractiveDeps<A>
where
    A: InteractiveApplication,
{
    InteractiveDeps {
        start_worker: Rc::new(|_| Ok(())),
        write_stderr: Rc::new(|_| Ok(())),
        write_stdout: Rc::new(|_| Ok(())),
        format_unexpected_error: Rc::new(|_| None),
        replace_process: Rc::new(|_, _| Ok(())),
    }
}

#[cfg(test)]
mod tests;
