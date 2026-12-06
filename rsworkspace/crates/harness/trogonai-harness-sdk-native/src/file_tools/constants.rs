//! The components this build carries and their compiled form.

use std::sync::{Arc, OnceLock};

use trogonai_harness_tool_roles::CompiledToolRoles;

/// Components as this crate carries them: each file name and its bytes.
pub(super) type Embedded = [(&'static str, &'static [u8])];

/// Embeds each named component from the directory `build.rs` found.
#[cfg(trogonai_sdk_embedded_file_tools)]
macro_rules! embedded {
    ($($name:literal),* $(,)?) => {
        &[$((
            $name,
            include_bytes!(concat!(env!("TROGONAI_SDK_EMBEDDED_FILE_TOOLS"), "/", $name))
                as &[u8],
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
