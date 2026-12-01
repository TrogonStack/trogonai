//! `workspace-mutation-tool` guest: one `write_file`, `edit_file` or
//! `create_folder` tool that stages a change, asks the host to authorize the
//! exact staged preview, and only then commits. `build.rs` selects the tool
//! from the `edit` and `create-folder` features.

#![deny(unsafe_code)]

mod constants;

#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "wit-bindgen generates the large `CallError` the export contract returns"
)]
mod bindings;

#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "the export macro generates unsafe glue and the contract's `CallError` is large"
)]
mod tool;
