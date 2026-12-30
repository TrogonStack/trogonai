//! `TROGONAI_HOSTED_HOOK_COMPONENT`: lifecycle hooks for a `hosted-acp` turn.
//!
//! Only the process that launches the turn can name the component. The hosted
//! client, a user profile and `TROGONAI_AGENT_HOOK_COMPONENT` cannot. The
//! component gets no import that reaches anything: no multiplexer pane is
//! granted, and one that asks for more than the hook world is refused.
//!
//! A hook narrows a hosted turn and never widens it. It may block a tool call
//! but not change one, because the client approves exactly what the model asked
//! for. A continuation it requests is another step of the same turn, so it
//! spends the client's step limit and needs the client's approval like any
//! other. Each call has a deadline, which also bounds how long a hook can delay
//! a cancellation.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::runtime::{Handle, Runtime};
use tokio::task::JoinSet;
use trogonai_harness_contracts::hook::{
    DuplicateHandlerNameError, HandlerError, HandlerName, Hook, PostTurnEndHandler, PostTurnEndInput, PreToolUseAction,
    PreToolUseHandler, PreToolUseInput, PrepareRequestAction, PrepareRequestHandler, PrepareRequestInput, StopAction,
    StopHandler, StopInput, TurnStartHandler, TurnStartInput,
};
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::{CancelToken, Tracer};
use trogonai_harness_tooling::hooks::{HookRuntime, HookRuntimeView};
use trogonai_harness_wasmtime_host::component_roles::RoleLimits;
use trogonai_harness_wasmtime_host::component_roles::hook::HookComponent;
use trogonai_harness_wasmtime_host::component_roles::hook_native;
use trogonai_harness_wasmtime_host::hosted::HostedHook;

pub use super::constants::HOSTED_VARIABLE;
use super::constants::{HOSTED_CALL_DEADLINE, HOSTED_HANDLER_NAME, HOSTED_REWRITE_REFUSED};

/// The component a launcher named, running apart from the turn it observes.
pub struct HostedHooks {
    view: HookRuntimeView,
    // Drives the component's calls. Dropping it ends them.
    _runtime: Runtime,
}

impl HostedHooks {
    /// What the hosted connection fires its lifecycle events at.
    #[must_use]
    pub fn view(&self) -> HookRuntimeView {
        self.view.clone()
    }
}

/// Loads the component the launch names, if it names one.
///
/// # Errors
///
/// Returns the message to print when the variable is set but names no absolute
/// path, or a component that cannot run or handles no event of a hosted turn.
pub fn select(environment: &dyn Environment) -> Result<Option<HostedHooks>, String> {
    selected_path(environment)?
        .map(|path| load(Path::new(&path)))
        .transpose()
        .map_err(|reason| format!("{HOSTED_VARIABLE}: {reason}"))
}

pub(crate) async fn select_for_guest(environment: &dyn Environment) -> Result<Option<HostedHook>, String> {
    let Some(path) = selected_path(environment)? else {
        return Ok(None);
    };
    HostedHook::load(Path::new(&path), HOSTED_CALL_DEADLINE)
        .await
        .map(Some)
        .map_err(|reason| format!("{HOSTED_VARIABLE}: {reason:#}"))
}

fn selected_path(environment: &dyn Environment) -> Result<Option<String>, String> {
    if !environment.contains(HOSTED_VARIABLE) {
        return Ok(None);
    }
    environment
        .var(HOSTED_VARIABLE)
        .filter(|path| Path::new(path).is_absolute())
        .map(Some)
        .ok_or_else(|| format!("{HOSTED_VARIABLE}: expected an absolute component path"))
}

fn load(path: &Path) -> Result<HostedHooks, String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("trogonai-hosted-hook")
        .enable_time()
        .build()
        .map_err(|_| "could not start the hook host".to_owned())?;
    let limits = RoleLimits {
        timeout: HOSTED_CALL_DEADLINE,
        ..RoleLimits::default()
    };
    let engine = trogonai_harness_wasmtime_host::engine().map_err(|error| format!("{error:#}"))?;
    let component = runtime
        .block_on(HookComponent::load(&engine, path, limits, CancelToken::new(), None))
        .map_err(|error| format!("{error:#}"))?;
    let tracer = Arc::new(Tracer::disabled());
    let component = hook_native::runtime(vec![component], tracer).map_err(|error| format!("{error:#}"))?;
    let name = HandlerName::new(HOSTED_HANDLER_NAME).map_err(|error| error.to_string())?;
    let view = bridge(name, component, runtime.handle().clone())
        .map_err(|error| error.to_string())?
        .ok_or("the component handles no event of a hosted turn")?;
    Ok(HostedHooks {
        view,
        _runtime: runtime,
    })
}

/// Fires `component`'s handlers for the events a hosted turn has. `None` when
/// it has a handler for none of them.
fn bridge(
    name: HandlerName,
    component: HookRuntimeView,
    runtime: Handle,
) -> Result<Option<HookRuntimeView>, DuplicateHandlerNameError> {
    let handled = [
        component.has_turn_start(),
        component.has_prepare_request(),
        component.has_pre_tool_use(),
        component.has_stop(),
        component.has_post_turn_end(),
    ];
    if !handled.contains(&true) {
        return Ok(None);
    }
    let [turn_start, prepare_request, pre_tool_use, stop, post_turn_end] = handled;
    let bridge = Arc::new(Bridge {
        name,
        component,
        runtime,
    });
    let mut hooks = HookRuntime::new(Arc::new(Tracer::disabled()));
    if turn_start {
        hooks.register_turn_start(bridge.clone())?;
    }
    if prepare_request {
        hooks.register_prepare_request(bridge.clone())?;
    }
    if pre_tool_use {
        hooks.register_pre_tool_use(bridge.clone())?;
    }
    if stop {
        hooks.register_stop(bridge.clone())?;
    }
    if post_turn_end {
        hooks.register_post_turn_end(bridge)?;
    }
    Ok(Some(hooks.freeze()))
}

/// Runs each event on the component's own runtime, so a busy guest leaves the
/// ACP connection reading, and an abandoned call stops with its caller.
struct Bridge {
    name: HandlerName,
    component: HookRuntimeView,
    runtime: Handle,
}

impl Bridge {
    async fn call<Output, Call>(&self, call: impl FnOnce(HookRuntimeView) -> Call) -> Result<Output, HandlerError>
    where
        Output: Send + 'static,
        Call: Future<Output = Output> + Send + 'static,
    {
        let mut running = JoinSet::new();
        running.spawn_on(call(self.component.clone()), &self.runtime);
        match running.join_next().await {
            Some(Ok(output)) => Ok(output),
            _ => Err(failed("the hook call did not finish")),
        }
    }
}

fn failed(reason: impl ToString) -> HandlerError {
    HandlerError::Failed {
        message: reason.to_string(),
    }
}

fn same_json(left: &str, right: &str) -> bool {
    let parse = serde_json::from_str::<serde_json::Value>;
    matches!((parse(left), parse(right)), (Ok(left), Ok(right)) if left == right)
}

impl Hook for Bridge {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl TurnStartHandler for Bridge {
    async fn run(&self, input: TurnStartInput) -> Result<(), HandlerError> {
        self.call(|hooks| async move { hooks.run_turn_start(input).await })
            .await
    }
}

#[async_trait]
impl PrepareRequestHandler for Bridge {
    async fn run(&self, input: PrepareRequestInput) -> Result<PrepareRequestAction, HandlerError> {
        self.call(|hooks| async move { hooks.run_prepare_request(input).await })
            .await
    }
}

#[async_trait]
impl PreToolUseHandler for Bridge {
    async fn run(&self, input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        let requested = input.arguments_json.clone();
        let action = self
            .call(|hooks| async move { hooks.run_pre_tool_use(input).await })
            .await?
            .map_err(failed)?;
        Ok(match action {
            PreToolUseAction::Rewrite { arguments_json } if same_json(&requested, &arguments_json) => {
                PreToolUseAction::Unchanged
            }
            PreToolUseAction::Rewrite { .. } => PreToolUseAction::Block {
                reason: HOSTED_REWRITE_REFUSED.to_owned(),
            },
            action => action,
        })
    }
}

#[async_trait]
impl StopHandler for Bridge {
    async fn run(&self, input: StopInput) -> Result<StopAction, HandlerError> {
        self.call(|hooks| async move { hooks.run_stop(input).await }).await
    }
}

#[async_trait]
impl PostTurnEndHandler for Bridge {
    async fn run(&self, input: PostTurnEndInput) -> Result<(), HandlerError> {
        self.call(|hooks| async move { hooks.run_post_turn_end(input).await })
            .await
    }
}

#[cfg(test)]
mod tests;
