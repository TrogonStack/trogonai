//! `process-tool` guest: `workspace_execute` runs one shell command through the
//! host-owned `process` import and reports exit status and output honestly.
//!
//! The guest only asks. The host decides whether the command may run, bounds
//! its time and output, and filters its environment.

#![deny(unsafe_code)]

#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "wit-bindgen generates the large `CallError` the export contract returns"
)]
mod bindings;

mod constants;
