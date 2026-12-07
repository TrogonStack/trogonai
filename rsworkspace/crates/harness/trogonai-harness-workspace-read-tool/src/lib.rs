#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! `workspace-read-tool` guests: `read_file` and `list_files` over host
//! workspace handles.
//!
//! The host lends handles under an admitted root; the guest reads through them
//! and renders what it read the way the native tool does, from the same code.
//! One role component describes exactly one tool, so this crate builds one
//! artifact per tool: `read_file` by default and `list_files` with the `list`
//! feature, as the search tool crate builds grep and glob.

#![deny(unsafe_code)]

// Each artifact links one tool's guest half. Both pure halves are compiled in
// every build so their tests run whichever artifact is being built.
#[cfg_attr(not(feature = "list"), allow(dead_code))]
mod list;
#[cfg_attr(feature = "list", allow(dead_code))]
mod read;
mod shown;

#[cfg(not(feature = "list"))]
#[path = "read_guest.rs"]
mod tool;

#[cfg(feature = "list")]
#[path = "list_guest.rs"]
mod tool;

#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "wit-bindgen generates the large `CallError` the export contract returns"
)]
mod bindings;
#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "the generated export glue is unsafe and the export contract's `CallError` is large"
)]
mod component;
mod constants;
