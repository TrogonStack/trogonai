//! Constants for the `script_sandbox_selection` module.

use std::sync::Arc;
use std::sync::OnceLock;
use trogonai_harness_host::ScriptSandbox;

/// The variable that selects the engine.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_SCRIPT_SANDBOX";

/// The value that selects djs rather than naming a component.
pub(super) const DJS: &str = "djs";

pub(super) static SELECTED: OnceLock<Option<Arc<dyn ScriptSandbox>>> = OnceLock::new();
