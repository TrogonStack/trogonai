//! Constants for the `native_bootstrap` module.

/// The file tool components `--allow-workspace-files` serves, in `directory`.
/// `tests` fails when one is not in the shared list.
pub const FILE_TOOL_COMPONENTS: [&str; 3] = [
    "trogonai-workspace-read-tool.wasm",
    "trogonai-write-tool.wasm",
    "trogonai-edit-tool.wasm",
];

/// The environment variable naming the file tool components' directory when
/// `--file-tool-components` is not given.
pub const FILE_TOOL_COMPONENTS_ENV: &str = "TROGONAI_FILE_TOOL_COMPONENTS";

/// The one list of the file-tool components, which the build scripts read too.
#[cfg(test)]
pub(super) mod shared;
