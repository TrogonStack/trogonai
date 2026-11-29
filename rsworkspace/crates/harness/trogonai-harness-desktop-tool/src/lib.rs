//! `desktop-tool` guest: `open_file` asks the host to open one file or `http`
//! or `https` URL in whatever the person's desktop opens it with.
//!
//! The guest only asks. The host decides whether the target is the one the
//! core approved, resolves paths, refuses every other URL scheme, and runs the
//! launcher.

#![deny(unsafe_code)]

#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "wit-bindgen generates the large `CallError` the export contract returns"
)]
mod bindings;

mod constants;
