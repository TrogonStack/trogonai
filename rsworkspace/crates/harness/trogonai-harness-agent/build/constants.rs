//! Values the build script checks for.

/// The artifacts `trogonai_harness_tool_roles::test_components` loads.
pub(crate) const ARTIFACTS: [&str; 10] = [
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
