//! `TROGONAI_AGENT_HOOK_COMPONENT`: where the lifecycle hook component is.
//!
//! The variable names a `status-hook` component, such as the
//! `trogonai-herdr-hook.wasm` that `mise run harness:component-herdr-hook` builds. It is
//! read once, beside the entry's other selections, so a path that does not
//! load fails the launch with a message instead of quietly doing nothing; the
//! interactive session registers the component for its lifecycle events.
//!
//! The component reaches only the multiplexer pane this process runs in, and
//! only when the environment names one (`HERDR_SOCKET_PATH` and
//! `HERDR_PANE_ID`, unless `TROGONAI_AGENT_HERDR=0`). Without that, it runs
//! and reaches nothing.
//!
//! A release build carries `trogonai-herdr-hook.wasm` inside the binary (see
//! `build.rs`). With nothing named by the variable, that copy runs whenever
//! the environment names a Herdr pane, and nothing is loaded otherwise. The
//! variable, when set, always wins.

mod constants;
pub mod hosted;

use std::path::Path;
use std::sync::Arc;

#[cfg(trogonai_embedded_herdr_hook)]
use constants::EMBEDDED;
#[cfg(not(trogonai_embedded_herdr_hook))]
use constants::EMBEDDED;
use constants::{EMBEDDED_NAME, SELECTED, VARIABLE};
use trogonai_harness_contracts::hook::DuplicateHandlerNameError;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host_native::{EmbeddedComponent, HookComponent, MultiplexerGrant};
use trogonai_harness_tooling::herdr::{Endpoint, REPLY_BUDGET};
use trogonai_harness_tooling::hooks::HookRuntime;

/// Loads the component `environment` selects, if it selects one.
///
/// # Errors
///
/// Returns the message to print when the variable is set but its component
/// cannot be loaded.
pub(crate) fn select(environment: &dyn Environment) -> Result<(), String> {
    let component = load(environment)?;
    let _ = SELECTED.set(component);
    Ok(())
}

fn load(environment: &dyn Environment) -> Result<Option<HookComponent>, String> {
    load_with(environment, EMBEDDED)
}

/// [`load`], with the embedded component given rather than compiled in.
fn load_with(
    environment: &dyn Environment,
    embedded: Option<EmbeddedComponent<'static>>,
) -> Result<Option<HookComponent>, String> {
    if let Some(path) = environment.var(VARIABLE).filter(|path| !path.trim().is_empty()) {
        return HookComponent::from_file(Path::new(path.trim()), grant(environment))
            .map(Some)
            .map_err(|error| format!("{VARIABLE}: {error}"));
    }
    // The embedded hook only reports to Herdr, so without a pane to report
    // to it is not started at all.
    let (Some(component), Some(grant)) = (embedded, grant(environment)) else {
        return Ok(None);
    };
    HookComponent::from_bytes(EMBEDDED_NAME, component, Some(grant))
        .map(Some)
        .map_err(|error| format!("the built-in Herdr hook: {error}"))
}

/// The pane the component may report to, when the environment names one.
fn grant(environment: &dyn Environment) -> Option<MultiplexerGrant> {
    let endpoint = Endpoint::from_env(environment)?;
    Some(MultiplexerGrant::new(
        endpoint.socket_path().to_owned(),
        endpoint.pane_id().to_owned(),
        socket(),
        REPLY_BUDGET,
    ))
}

#[cfg(unix)]
fn socket() -> Arc<dyn trogonai_harness_host::LineSocket> {
    Arc::new(trogonai_harness_host_native::NativeLineSocket::new())
}

#[cfg(not(unix))]
fn socket() -> Arc<dyn trogonai_harness_host::LineSocket> {
    Arc::new(trogonai_harness_host::NoLineSocket)
}

/// Registers the selected component, if any, for every lifecycle event it
/// may observe. It runs only the ones it advertises.
///
/// # Errors
///
/// Returns [`DuplicateHandlerNameError`] when `runtime` already holds a handler
/// under the component's name.
pub fn register(runtime: &mut HookRuntime) -> Result<(), DuplicateHandlerNameError> {
    match SELECTED.get() {
        Some(Some(component)) => register_component(runtime, component),
        _ => Ok(()),
    }
}

fn register_component(runtime: &mut HookRuntime, component: &HookComponent) -> Result<(), DuplicateHandlerNameError> {
    let component = Arc::new(component.clone());
    runtime.register_session_start(component.clone())?;
    runtime.register_turn_start(component.clone())?;
    runtime.register_attention_required(component.clone())?;
    runtime.register_post_turn_end(component.clone())?;
    runtime.register_session_end(component)
}

/// Keeps terminal shutdown final even when a detached turn retains a clone.
pub fn retire_after_session_end() {
    if let Some(Some(component)) = SELECTED.get() {
        component.retire_after_session_end();
    }
}

/// Stops the selected component after its last event, if one was selected.
/// Only the interactive app calls it, so a headless build leaves it out.
pub fn shutdown() {
    if let Some(Some(component)) = SELECTED.get() {
        component.shutdown();
    }
}

#[cfg(test)]
mod tests;
