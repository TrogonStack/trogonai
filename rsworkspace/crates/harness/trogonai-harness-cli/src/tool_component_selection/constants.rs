//! Constants for the `tool_component_selection` module.

use super::Compiled;
use super::Embedded;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::thread::JoinHandle;

/// The variable that names the components' directory.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_TOOL_COMPONENTS";

/// The selection that once kept the native file tools, refused by name.
pub(super) const NATIVE: &str = "native";

/// Why a binary that carries no components has no file tools.
pub(super) const MISSING: &str = "this build carries no file-tool components, so it has no file tools; \
                       run `mise run harness:components` and rebuild";

/// The file-tool components this binary carries, when it was built with them.
#[cfg(trogonai_embedded_tool_components)]
#[allow(
    unsafe_code,
    reason = "a release vouches for the precompiled code it embeds; see `embedded_component!`"
)]
pub(super) const EMBEDDED: Option<&Embedded> = Some(embedded!(
    "trogonai-workspace-read-tool",
    "trogonai-list-files-tool",
    "trogonai-grep-tool",
    "trogonai-glob-tool",
    "trogonai-write-tool",
    "trogonai-edit-tool",
    "trogonai-create-folder-tool",
    "trogonai-delete-tool",
    "trogonai-rename-tool",
    "trogonai-copy-tool",
));

/// The file-tool components this binary carries, when it was built with them.
#[cfg(not(trogonai_embedded_tool_components))]
pub(super) const EMBEDDED: Option<&Embedded> = None;

/// The selected components being compiled, until a registry first needs them.
pub(super) static COMPILING: Mutex<Option<JoinHandle<Compiled>>> = Mutex::new(None);

/// The selected components, once compiled, or why they could not be.
pub(super) static SELECTED: OnceLock<Compiled> = OnceLock::new();
