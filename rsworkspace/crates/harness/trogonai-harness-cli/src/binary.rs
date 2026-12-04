//! The process entry both binaries share: `trogonai-agent`, which is
//! headless, and `trogonai-tui`, which adds the interactive application.
//!
//! It is a module of each binary rather than of the library because it
//! reaches the hidden terminal helper modes, which only a binary may compose
//! (see `launcher`). `trogonai-tui` includes this file, `launcher` and
//! `terminal_modes` by path.

use std::process::ExitCode;

use trogonai_harness_cli::entry::InteractiveRunner;
use trogonai_harness_cli::surface::run::write_real_stderr;

use crate::terminal_modes;

/// Runs this process: a hidden terminal helper mode when one is asked for,
/// otherwise the command line, with `interactive` when the binary has it.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "the launcher decides before any `Environment` exists whether to hand control to the entry point, and that choice depends on the real process environment, so the read is not rerouted"
    )
)]
pub(crate) fn run(interactive: Option<&InteractiveRunner>) -> ExitCode {
    // `std::env::args` panics on an argument that is not valid UTF-8, which a Unix path is free to be.
    let mut raw_args = Vec::new();
    for (index, arg) in std::env::args_os().enumerate() {
        match arg.into_string() {
            Ok(arg) => raw_args.push(arg),
            Err(_) => {
                let _ = write_real_stderr(&format!("trogonai-agent: argument {index} is not valid UTF-8\n"));
                return ExitCode::from(1);
            }
        }
    }
    // A binary that carries the interactive application starts it when given
    // no command; `trogonai-agent` prints its help instead.
    if interactive.is_some() && raw_args.len() == 1 {
        raw_args.push("tui".to_owned());
    }
    if std::env::var_os("TROGONAI_AGENT_EXECUTION_BACKEND").is_some_and(|value| value != "direct")
        || std::env::var_os("TROGONAI_AGENT_EGRESS_POLICY").is_some()
    {
        return ExitCode::from(trogonai_harness_cli::entry::main_with(&raw_args, interactive));
    }
    if let Some(mode) = terminal_modes::selected(&raw_args) {
        return ExitCode::from(if terminal_modes::run(mode, &raw_args).is_ok() {
            0
        } else {
            1
        });
    }
    ExitCode::from(trogonai_harness_cli::entry::main_with(&raw_args, interactive))
}
