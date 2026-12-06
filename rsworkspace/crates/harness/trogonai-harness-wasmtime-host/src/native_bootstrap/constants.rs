//! Constants for the `native_bootstrap` module.

/// The file tool components `--allow-workspace-files` serves, in `directory`.
pub const FILE_TOOL_COMPONENTS: [&str; 3] = [
    "trogonai-workspace-read-tool.wasm",
    "trogonai-write-tool.wasm",
    "trogonai-edit-tool.wasm",
];

/// The environment variable naming the file tool components' directory when
/// `--file-tool-components` is not given.
pub const FILE_TOOL_COMPONENTS_ENV: &str = "TROGONAI_FILE_TOOL_COMPONENTS";
