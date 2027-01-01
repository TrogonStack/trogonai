//! `TROGONAI_AGENT_MODEL_CALL_COMPONENT`: the per-model-call plugin an
//! `acp` or `ask` launch runs.
//!
//! Only the process environment of the launcher selects it. The plugin is
//! shown the outline of each request and none of its text. A native `ask`
//! or `acp` child turn receives the same plugin with excerpts withheld and
//! no parent hook. Hosted ACP stays excluded.

mod constants;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Arc;

use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::model_call_plugin::ModelCallPlugin;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host_native::model_call_component::ModelCallComponent;

use constants::VARIABLE;

/// The plugin `environment` selects, if it selects one.
///
/// # Errors
/// Returns the message to print when the variable is set and does not name
/// an absolute path to a component that loads.
pub(super) fn select(environment: &dyn Environment) -> Result<Option<ModelCallPlugin>, String> {
    if !environment.contains(VARIABLE) {
        return Ok(None);
    }
    let path = environment
        .var(VARIABLE)
        .filter(|path| Path::new(path).is_absolute())
        .ok_or_else(|| format!("{VARIABLE} must be an absolute path to a model-call component"))?;
    let component = ModelCallComponent::from_file(Path::new(&path)).map_err(|error| format!("{VARIABLE}: {error}"))?;
    Ok(Some(ModelCallPlugin::new(Arc::new(component))))
}

/// `launch` running `plugin` around each model call, when one was selected.
pub(super) fn install<T>(launch: LaunchConfig<T>, plugin: Option<ModelCallPlugin>) -> LaunchConfig<T> {
    match plugin {
        Some(plugin) => {
            let inner = launch.model_call_hook.clone();
            launch.with_model_call_hook(plugin.hook(inner))
        }
        None => launch,
    }
}
