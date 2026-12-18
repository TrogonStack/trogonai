//! Values the build script checks for.

/// The components `mise run harness:file-tool-components` builds, and the CLI
/// build script embeds into the binary these tests launch (its
/// `TOOL_COMPONENTS`).
pub(crate) const TOOL_COMPONENTS: [&str; 10] = [
    "trogonai-workspace-read-tool.wasm",
    "trogonai-list-files-tool.wasm",
    "trogonai-grep-tool.wasm",
    "trogonai-glob-tool.wasm",
    "trogonai-write-tool.wasm",
    "trogonai-edit-tool.wasm",
    "trogonai-create-folder-tool.wasm",
    "trogonai-delete-tool.wasm",
    "trogonai-rename-tool.wasm",
    "trogonai-copy-tool.wasm",
];
