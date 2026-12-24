//! `TROGONAI_AGENT_SCRIPT_SANDBOX`: which code-mode engine runs programs, which turns code mode on.
//!
//! Code mode (`mcp_run_script`) is off unless this is set. `djs` selects the
//! djs engine built into the agent; anything else is the path of the QuickJS
//! component built by `mise run harness:component-script-sandbox`. It is read once,
//! where the entry validates its other `TROGONAI_*` selections, so a path that
//! does not load fails the launch with a message instead of quietly leaving the
//! tool out. Every host the process builds then shares the one sandbox, so the
//! engine is compiled once per process.

mod constants;

use std::path::Path;
use std::sync::Arc;

use constants::{DJS, SELECTED, VARIABLE};
use trogonai_harness_host::ScriptSandbox;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host_native::script_sandbox::WasmScriptSandbox;
use trogonai_harness_script_djs::DjsScriptSandbox;

/// Loads the engine `environment` selects, if it selects one.
///
/// # Errors
///
/// Returns the message to print when the variable is set but its engine
/// cannot be loaded.
pub(crate) fn select(environment: &dyn Environment) -> Result<(), String> {
    let Some(path) = environment.var(VARIABLE).filter(|path| !path.trim().is_empty()) else {
        let _ = SELECTED.set(None);
        return Ok(());
    };
    let sandbox: Arc<dyn ScriptSandbox> = if path.trim() == DJS {
        Arc::new(DjsScriptSandbox::new().map_err(|error| format!("{VARIABLE}: {error}"))?)
    } else {
        Arc::new(WasmScriptSandbox::from_file(Path::new(path.trim())).map_err(|error| format!("{VARIABLE}: {error}"))?)
    };
    let _ = SELECTED.set(Some(sandbox));
    Ok(())
}

/// The sandbox [`select`] loaded, or `None` when code mode is off.
pub fn selected() -> Option<Arc<dyn ScriptSandbox>> {
    SELECTED.get().cloned().flatten()
}
