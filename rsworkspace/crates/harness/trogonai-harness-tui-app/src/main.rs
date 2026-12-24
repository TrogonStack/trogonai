#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! The `trogonai-tui` command: every `trogonai-agent` command, plus the
//! interactive terminal application.
//!
//! The process entry, `launcher` and `terminal_modes` are the CLI binary's own
//! modules, included by path so both binaries run the same entry and the same
//! hidden terminal helper modes.

#[path = "../../trogonai-harness-cli/src/binary.rs"]
mod binary;
#[path = "../../trogonai-harness-cli/src/launcher.rs"]
mod launcher;
#[path = "../../trogonai-harness-cli/src/terminal_modes.rs"]
mod terminal_modes;

use std::process::ExitCode;

fn main() -> ExitCode {
    trogonai_harness_tui_app::install_terminal_restore();
    binary::run(Some(&trogonai_harness_tui_app::interactive::run_native))
}
