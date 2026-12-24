//! Values the build script checks for.

// The components `mise run harness:file-tool-components` builds, and the CLI
// build script embeds into the binary these tests launch.
include!("../../trogonai-harness-cli/tool_components/constants.rs");

/// The component that reports a session to its Herdr pane.
pub(crate) const HERDR_HOOK_COMPONENT: &str = "trogonai-herdr-hook.wasm";
