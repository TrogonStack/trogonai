//! A hook has its own store, receives no ambient grants and cannot select a route.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, OwnedMutexGuard};
use trogonai_harness_contracts::hook::MAX_HOOK_ARGUMENTS_JSON_BYTES;
use trogonai_harness_host::CancelToken;
use wasmtime::Engine;
use wasmtime::component::types::ComponentItem;
use wasmtime::component::{Accessor, Component, HasSelf};

use super::HostedState;
use super::bindings::trogonstack::trogonai::hosted_hooks::{Host, HostWithStore};
use super::constants::{HOOK_METHODS, HOSTED_HOOKS};
use crate::component_roles::RoleLimits;
use crate::component_roles::hook::{HookComponent, types as wit};
use wit::{HandlerError, HookEvent, PreToolUseAction};

/// The isolated hook selected once by the launcher for this connection.
pub struct HostedHook {
    events: Vec<HookEvent>,
    component: Arc<Mutex<HookComponent>>,
}

impl HostedHook {
    /// Opens a trusted hook with no multiplexer grant and a per-call deadline.
    ///
    /// # Errors
    /// Refuses a relative path, unsupported component or registration that
    /// cannot handle any event of a hosted turn.
    pub async fn load(path: &Path, timeout: Duration) -> anyhow::Result<Self> {
        anyhow::ensure!(path.is_absolute(), "expected an absolute component path");
        let limits = RoleLimits {
            timeout,
            ..RoleLimits::default()
        };
        let component = HookComponent::load(&crate::engine()?, path, limits, CancelToken::new(), None).await?;
        let events: Vec<_> = [
            HookEvent::TurnStart,
            HookEvent::PrepareRequest,
            HookEvent::PreToolUse,
            HookEvent::Stop,
            HookEvent::PostTurnEnd,
        ]
        .into_iter()
        .filter(|event| component.handles(*event))
        .collect();
        anyhow::ensure!(!events.is_empty(), "the component handles no event of a hosted turn");
        Ok(Self {
            events,
            component: Arc::new(Mutex::new(component)),
        })
    }
}

pub(super) fn require_bridge(engine: &Engine, component: &Component) -> anyhow::Result<()> {
    let world = component.component_type();
    let Some(ComponentItem::ComponentInstance(interface)) = world.get_import(engine, HOSTED_HOOKS).map(|item| item.ty)
    else {
        anyhow::bail!("the hosted guest does not import lifecycle hooks");
    };
    for method in HOOK_METHODS {
        anyhow::ensure!(
            matches!(
                interface.get_export(engine, method).map(|item| item.ty),
                Some(ComponentItem::ComponentFunc(_))
            ),
            "missing hosted hook import: {method}"
        );
    }
    Ok(())
}

impl Host for HostedState {
    fn events(&mut self) -> Vec<HookEvent> {
        self.hook.as_ref().map(|hook| hook.events.clone()).unwrap_or_default()
    }
}

fn failed() -> HandlerError {
    HandlerError::Failed("hosted hook failed".to_owned())
}

fn acquire(
    accessor: &Accessor<HostedState, HasSelf<HostedState>>,
    invocation: &wit::Invocation,
) -> Result<OwnedMutexGuard<HookComponent>, HandlerError> {
    if !matches!(invocation.scope.kind, wit::ScopeKind::Acp) {
        return Err(failed());
    }
    let component = accessor
        .with(|mut access| access.get().hook.as_ref().map(|hook| Arc::clone(&hook.component)))
        .ok_or_else(failed)?;
    // Never queue a second call behind an abandoned or hung event.
    component.try_lock_owned().map_err(|_| failed())
}

impl HostWithStore<HostedState> for HasSelf<HostedState> {
    async fn turn_start(
        accessor: &Accessor<HostedState, Self>,
        input: wit::TurnStartInput,
    ) -> Result<(), HandlerError> {
        acquire(accessor, &input.invocation)?
            .turn_start(input)
            .await
            .map_err(|_| failed())
    }

    async fn prepare_request(
        accessor: &Accessor<HostedState, Self>,
        input: wit::PrepareRequestInput,
    ) -> Result<wit::PrepareRequestAction, HandlerError> {
        acquire(accessor, &input.invocation)?
            .prepare_request(input)
            .await
            .map_err(|_| failed())
    }

    async fn pre_tool_use(
        accessor: &Accessor<HostedState, Self>,
        input: wit::PreToolUseInput,
    ) -> Result<PreToolUseAction, HandlerError> {
        if input.arguments_json.len() > MAX_HOOK_ARGUMENTS_JSON_BYTES {
            return Err(failed());
        }
        let requested = input.arguments_json.clone();
        let action = acquire(accessor, &input.invocation)?
            .pre_tool_use(input)
            .await
            .map_err(|_| failed())?;
        if let PreToolUseAction::Rewrite(replacement) = action {
            let parse = serde_json::from_str::<serde_json::Value>;
            if matches!((parse(&requested), parse(&replacement)), (Ok(before), Ok(after)) if before == after) {
                return Ok(PreToolUseAction::Unchanged);
            }
            return Ok(PreToolUseAction::Block("A lifecycle hook tried to change this call. The call did not run, because hosted hooks may only allow or block.".to_owned()));
        }
        Ok(action)
    }

    async fn stop(
        accessor: &Accessor<HostedState, Self>,
        input: wit::StopInput,
    ) -> Result<wit::StopAction, HandlerError> {
        acquire(accessor, &input.invocation)?
            .stop(input)
            .await
            .map_err(|_| failed())
    }

    async fn post_turn_end(
        accessor: &Accessor<HostedState, Self>,
        input: wit::PostTurnEndInput,
    ) -> Result<(), HandlerError> {
        acquire(accessor, &input.invocation)?
            .post_turn_end(input)
            .await
            .map_err(|_| failed())
    }
}
