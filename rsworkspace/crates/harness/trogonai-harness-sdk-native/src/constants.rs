//! Names shared by this crate and its build script.

/// The environment variable that names the directory the build script embeds the tool components from.
#[allow(
    dead_code,
    reason = "Only the build script reads it; the library shares this file for the component names."
)]
pub(crate) const EMBED_VARIABLE: &str = "TROGONAI_AGENT_EMBED_TOOL_COMPONENTS";

/// The components a native session's file tools come from, as `mise run components` names them.
#[allow(
    dead_code,
    reason = "The build script and the tests read the names; the library embeds them by literal."
)]
pub(crate) const FILE_TOOL_COMPONENTS: [&str; 4] = [
    "trogonai-workspace-read-tool.wasm",
    "trogonai-list-files-tool.wasm",
    "trogonai-grep-tool.wasm",
    "trogonai-glob-tool.wasm",
];
