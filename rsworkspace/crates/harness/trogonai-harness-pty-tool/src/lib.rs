//! `pty-tool` guest: `terminal_run` runs one shell command on a host-owned
//! pseudo-terminal and returns what it printed and how it ended.
//!
//! The guest only asks. The host decides whether the command may run, bounds
//! its output and wall time, filters its environment, and kills its process
//! group when the call ends.

#![deny(unsafe_code)]

#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "wit-bindgen generates the large `CallError` the export contract returns"
)]
mod bindings;

mod constants;
