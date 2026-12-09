#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! The `trogonai` command.
//!
//! `launcher` stays a module of this binary, not the library: it is the one
//! place allowed to depend on `trogonai-harness-host`, `trogonai-harness-host-native` and `trogonai-harness-terminal`
//! all at once (see its own module doc), and nothing outside the binary
//! calls it.

mod binary;
mod launcher;
mod terminal_modes;

use std::process::ExitCode;

fn main() -> ExitCode {
    binary::run(None)
}
