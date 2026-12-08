#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! The model-facing text of the tools served both by the native host and by a
//! component, written once.
//!
//! A tool the model can be offered either way must read the same both ways:
//! the model cannot tell which served it, and a wording that drifts between
//! the two teaches it two different tools. Each description and schema in
//! `constants.rs` is the one both sides use.
//!
//! Schemas are compact JSON strings rather than values, because a component
//! hands its host a string. The native side parses the same string, and with
//! key order preserved the two are the same value, so a provider sees the same
//! bytes whichever side served the tool.
//!
//! The shared sentences are macros, not constants, so that `concat!` can build
//! the texts out of them at compile time.

#![no_std]
#![forbid(unsafe_code)]

/// The sentence a tool that can reach approved external paths says about
/// paths.
///
/// The wording is the model's only account of what it may reach, so it is
/// kept whole: shortening it to "a path" is what makes a model stop offering
/// external reads the permission layer would have allowed.
#[macro_export]
macro_rules! external_paths {
    () => {
        "Paths may be workspace-relative or external using an absolute path, ~/..., or a relative workspace escape such as ../...; external access is subject to permission policy."
    };
}

/// What a required path field of a tool that can reach external paths says.
#[macro_export]
macro_rules! external_path_field {
    () => {
        "File path relative to the workspace root, or an external path using an absolute path, ~/..., or a relative workspace escape such as ../...; external access is subject to permission policy."
    };
}

/// The sentence a tool confined to the workspace says about paths.
#[macro_export]
macro_rules! workspace_paths {
    () => {
        "Paths are relative to the workspace root."
    };
}

mod constants;

pub use constants::{
    GLOB_FILES_DESCRIPTION, GLOB_FILES_SCHEMA, LIST_FILES_DESCRIPTION, LIST_FILES_PATH_DESCRIPTION, LIST_FILES_SCHEMA,
    OPEN_FILE_DESCRIPTION, OPEN_FILE_SCHEMA, READ_FILE_DESCRIPTION, READ_FILE_SCHEMA, WEB_FETCH_DESCRIPTION,
    WEB_FETCH_SCHEMA, WORKSPACE_EXECUTE_DESCRIPTION, WORKSPACE_EXECUTE_SCHEMA,
};

#[cfg(test)]
mod tests;
