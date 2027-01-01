//! The components this build carries and their compiled form.

use std::sync::{Arc, OnceLock};

use trogonai_harness_tool_roles::{CompiledToolRoles, EmbeddedComponent};

/// Components as this crate carries them: each file name and its bytes.
pub(super) type Embedded = [EmbeddedComponent<'static>];

/// Embeds each named component from the directory `build.rs` found.
#[cfg(trogonai_sdk_embedded_file_tools)]
macro_rules! embedded {
    ($($name:literal),* $(,)?) => {
        &[$(EmbeddedComponent::new(
            $name,
            include_bytes!(concat!(env!("TROGONAI_SDK_EMBEDDED_FILE_TOOLS"), "/", $name)),
        )),*]
    };
}

/// The components this build carries.
#[cfg(trogonai_sdk_embedded_file_tools)]
pub(super) const EMBEDDED: Option<&Embedded> = Some(embedded!(
    "trogonai-workspace-read-tool.wasm",
    "trogonai-list-files-tool.wasm",
    "trogonai-grep-tool.wasm",
    "trogonai-glob-tool.wasm",
));

/// The components this build carries.
#[cfg(not(trogonai_sdk_embedded_file_tools))]
pub(super) const EMBEDDED: Option<&Embedded> = None;

/// The carried components, compiled once per process.
pub(super) static COMPILED: OnceLock<Result<Arc<CompiledToolRoles>, String>> = OnceLock::new();

/// The one list of the file-tool components, which the build scripts of other
/// crates read too.
#[cfg(test)]
pub(super) mod shared;

#[cfg(trogonai_sdk_embedded_write_tool)]
pub(super) const WRITE: Option<&Embedded> = Some(embedded!("trogonai-write-tool.wasm"));

#[cfg(not(trogonai_sdk_embedded_write_tool))]
pub(super) const WRITE: Option<&Embedded> = None;

pub(super) static COMPILED_WRITE: OnceLock<Result<Arc<CompiledToolRoles>, String>> = OnceLock::new();
