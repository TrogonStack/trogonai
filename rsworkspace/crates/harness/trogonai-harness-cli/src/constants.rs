//! Names shared by this crate and its build script: the build variables
//! `build.rs` reads, and the file-tool components a release embeds.

/// The build variable naming the component to embed.
#[allow(
    dead_code,
    reason = "Only the build script reads it; the library shares this file for the component names."
)]
pub(crate) const EMBED_VARIABLE: &str = "TROGONAI_AGENT_EMBED_HERDR_HOOK";

/// The build variable naming the contract checker to embed, for the same
/// reason: a release that can be held to a task contract with nothing beside it.
#[allow(
    dead_code,
    reason = "Only the build script reads it; the library shares this file for the component names."
)]
pub(crate) const EMBED_CHECKER_VARIABLE: &str = "TROGONAI_AGENT_EMBED_CONTRACT_CHECKER";

/// The build variable naming the contract approver to embed.
#[allow(
    dead_code,
    reason = "Only the build script reads it; the library shares this file for the component names."
)]
pub(crate) const EMBED_APPROVER_VARIABLE: &str = "TROGONAI_AGENT_EMBED_CONTRACT_APPROVER";

/// The build variable naming the OTLP exporter component to embed, so a
/// release can export its telemetry with nothing installed beside it.
#[allow(
    dead_code,
    reason = "Only the build script reads it; the library shares this file for the component names."
)]
pub(crate) const OTLP_EXPORTER_VARIABLE: &str = "TROGONAI_AGENT_EMBED_OTLP_EXPORTER";

/// The build variable naming the directory of file-tool components to embed.
#[allow(
    dead_code,
    reason = "Only the build script reads it; the library shares this file for the component names."
)]
pub(crate) const EMBED_TOOLS_VARIABLE: &str = "TROGONAI_AGENT_EMBED_TOOL_COMPONENTS";

/// The build variable naming the directory of the file-tool and check
/// components' precompiled code, `<name>.cwasm` for each, to embed beside them.
#[allow(
    dead_code,
    reason = "Only the build script reads it; the library shares this file for the component names."
)]
pub(crate) const EMBED_PRECOMPILED_TOOLS_VARIABLE: &str = "TROGONAI_AGENT_EMBED_PRECOMPILED_TOOL_COMPONENTS";

/// The `run_check` component, embedded beside the file tools.
pub(crate) const CHECK_TOOL_COMPONENT: &str = "trogonai-check-tool.wasm";

/// The components a tool-component directory must hold, and a release embeds.
///
/// `build.rs` embeds them into a release and `tool_component_selection` loads
/// them, both from this one list, so the two can never name different sets.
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
