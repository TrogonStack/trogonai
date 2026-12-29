//! Ordered hook instances. Failed guards deny; other failed handlers skip.
//!
//! One loader serves `pure-hook` and `status-hook`: both export the same
//! `hook` interface, and the only import a hook may add is `multiplexer`,
//! which reaches nothing unless the host was given a [`MultiplexerGrant`].

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use trogonai_harness_contracts::hook::{
    HandlerName, MAX_HOOK_ARGUMENTS_JSON_BYTES, MAX_HOOK_CONTEXT_BYTES, MAX_HOOK_REASON_BYTES,
};
use trogonai_harness_host::{CancelToken, LineSocket, LineSocketError, admissible_line};
use trogonai_harness_tooling::herdr::{Endpoint, REPLY_BUDGET};
use wasmtime::Engine;
use wasmtime::component::{Accessor, HasSelf, Linker};

use super::{BaseState, RoleLimits, RoleState, Runtime, bounded, json_object, load};
use crate::ComponentRole;

/// Generated versioned hook exports and the `multiplexer` import.
///
/// Bound to `status-hook`, whose exports are `pure-hook`'s: a pure hook
/// instantiates through the same bindings and never calls the import.
#[allow(missing_docs)]
pub mod bindings;
/// Typed inputs and actions shared by the adapter and generated exports.
pub use bindings::trogonstack::trogonai_hook::types;
use types::{
    AttentionRequiredInput, HookEvent, PostTurnEndInput, PreToolUseAction, PreToolUseInput, PrepareRequestAction,
    PrepareRequestInput, SessionEndInput, SessionStartInput, StopAction, StopInput, TurnStartInput,
};

#[derive(Debug, thiserror::Error)]
#[error("component hook returned {0:?}")]
struct ReturnedError(types::HandlerError);

use bindings::trogonstack::trogonai_hook::multiplexer::{self, SendError};

mod constants;
use constants::HOOK_EVENTS;
pub(super) use constants::{HOOK_EXPORT, HOOK_IMPORTS};

/// The longest line a hook may send, newline excluded.
pub use trogonai_harness_host::MAX_LINE_BYTES as MAX_MULTIPLEXER_LINE_BYTES;

/// The multiplexer pane a `status-hook` may report to, and how to reach it.
///
/// Built by the host from its own environment; the guest only ever sees the
/// pane id and can send lines nowhere but here.
#[derive(Clone)]
pub struct MultiplexerGrant {
    endpoint: Endpoint,
    socket: Arc<dyn LineSocket>,
}

impl MultiplexerGrant {
    /// A grant to `endpoint`, reached through `socket`.
    #[must_use]
    pub fn new(endpoint: Endpoint, socket: Arc<dyn LineSocket>) -> Self {
        Self { endpoint, socket }
    }
}

struct State {
    base: BaseState,
    multiplexer: Option<MultiplexerGrant>,
}
impl RoleState for State {
    fn base(&mut self) -> &mut BaseState {
        &mut self.base
    }
}

impl multiplexer::Host for State {
    fn pane(&mut self) -> Option<String> {
        self.multiplexer
            .as_ref()
            .map(|grant| grant.endpoint.pane_id().to_owned())
    }
}

impl multiplexer::HostWithStore<State> for HasSelf<State> {
    fn send(accessor: &Accessor<State, Self>, line: String) -> impl Future<Output = Result<(), SendError>> + Send {
        let grant = accessor.with(|mut access| access.get().multiplexer.clone());
        async move {
            let grant = grant.ok_or(SendError::Unavailable)?;
            if !admissible_line(&line) {
                return Err(SendError::InvalidLine);
            }
            grant
                .socket
                .exchange(grant.endpoint.socket_path(), &line, REPLY_BUDGET)
                .await
                .map_err(|error| match error {
                    LineSocketError::Unsupported => SendError::Unavailable,
                    LineSocketError::NotConnected(_) => SendError::NotConnected,
                    LineSocketError::Failed(_) => SendError::Failed,
                })
        }
    }
}

/// One loaded hook instance. Mutable access serializes every call.
pub struct HookComponent {
    runtime: Option<Runtime<State>>,
    guest: bindings::StatusHook,
    pub(super) name: HandlerName,
    pub(super) events: Vec<HookEvent>,
}

impl HookComponent {
    /// Loads and validates all advertised events before exposing the handler.
    ///
    /// `grant` is the only reach a hook gets. Without one, a `status-hook`
    /// finds no multiplexer: `pane` answers none and every `send` answers
    /// `unavailable`.
    pub async fn load(
        engine: &Engine,
        path: impl AsRef<Path>,
        limits: RoleLimits,
        cancel: CancelToken,
        grant: Option<MultiplexerGrant>,
    ) -> anyhow::Result<Self> {
        let component = load(engine, path.as_ref(), ComponentRole::Hook, HOOK_IMPORTS, HOOK_EXPORT)?;
        let mut runtime = Runtime::new(
            engine,
            State {
                base: BaseState::new(limits, cancel.clone())?,
                multiplexer: grant,
            },
        );
        let mut linker = Linker::new(engine);
        multiplexer::add_to_linker::<State, HasSelf<State>>(&mut linker, |state| state)?;
        let guest = bounded(limits.timeout, cancel.clone(), async {
            Ok(bindings::StatusHook::instantiate_async(&mut runtime.store, &component, &linker).await?)
        })
        .await?;
        let registration = bounded(limits.timeout, cancel, async {
            Ok(runtime
                .store
                .run_concurrent(async |accessor| guest.trogonstack_trogonai_hook_hook().call_describe(accessor).await)
                .await??)
        })
        .await?;
        let name = HandlerName::new(registration.name)?;
        anyhow::ensure!(
            !registration.events.is_empty() && registration.events.len() <= HOOK_EVENTS,
            "hook must advertise between one and {HOOK_EVENTS} events"
        );
        let mut seen = BTreeSet::new();
        anyhow::ensure!(
            registration.events.iter().all(|event| seen.insert(*event as u8)),
            "hook advertises duplicate events"
        );
        Ok(Self {
            runtime: Some(runtime),
            guest,
            name,
            events: registration.events,
        })
    }

    /// The validated registration identity.
    #[must_use]
    pub fn name(&self) -> &str {
        self.name.as_str()
    }

    pub(crate) fn handles(&self, event: HookEvent) -> bool {
        self.events.contains(&event)
    }

    fn take_runtime(&mut self) -> anyhow::Result<Runtime<State>> {
        self.runtime
            .take()
            .ok_or_else(|| anyhow::anyhow!("hook instance failed previously"))
    }

    fn settle<T>(&mut self, runtime: Runtime<State>, result: anyhow::Result<T>) -> anyhow::Result<T> {
        if result.is_ok() || result.as_ref().is_err_and(|error| error.is::<ReturnedError>()) {
            self.runtime = Some(runtime);
        }
        result
    }

    /// Runs a guard and refuses this effect on any failure or malformed rewrite.
    pub async fn pre_tool_use(&mut self, input: PreToolUseInput) -> anyhow::Result<PreToolUseAction> {
        anyhow::ensure!(self.handles(HookEvent::PreToolUse), "hook did not advertise PreToolUse");
        json_object(&input.arguments_json, MAX_HOOK_ARGUMENTS_JSON_BYTES)?;
        let mut runtime = self.take_runtime()?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    self.guest
                        .trogonstack_trogonai_hook_hook()
                        .call_pre_tool_use(accessor, input)
                        .await
                })
                .await??
                .map_err(|error| anyhow::Error::new(ReturnedError(error)))
        })
        .await;
        let action = self.settle(runtime, result)?;
        match &action {
            PreToolUseAction::Rewrite(value) => json_object(value, MAX_HOOK_ARGUMENTS_JSON_BYTES)?,
            PreToolUseAction::Block(reason) => {
                anyhow::ensure!(reason.len() <= MAX_HOOK_REASON_BYTES, "hook reason exceeds limit")
            }
            PreToolUseAction::Unchanged => {}
        }
        Ok(action)
    }

    /// Runs a stop handler; caller continues to later handlers on an error.
    pub async fn stop(&mut self, input: StopInput) -> anyhow::Result<StopAction> {
        anyhow::ensure!(self.handles(HookEvent::Stop), "hook did not advertise Stop");
        let can_continue = input.can_continue;
        let mut runtime = self.take_runtime()?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    self.guest
                        .trogonstack_trogonai_hook_hook()
                        .call_stop(accessor, input)
                        .await
                })
                .await??
                .map_err(|error| anyhow::Error::new(ReturnedError(error)))
        })
        .await;
        let action = self.settle(runtime, result)?;
        if let StopAction::ContinueOnce(context) = &action {
            anyhow::ensure!(
                can_continue && !context.trim().is_empty() && context.len() <= MAX_HOOK_CONTEXT_BYTES,
                "invalid hook continuation"
            );
        }
        Ok(action)
    }

    /// Runs the advertised post-turn observer without changing the accepted turn.
    pub async fn post_turn_end(&mut self, input: PostTurnEndInput) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.handles(HookEvent::PostTurnEnd),
            "hook did not advertise PostTurnEnd"
        );
        let mut runtime = self.take_runtime()?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    self.guest
                        .trogonstack_trogonai_hook_hook()
                        .call_post_turn_end(accessor, input)
                        .await
                })
                .await??
                .map_err(|error| anyhow::Error::new(ReturnedError(error)))
        })
        .await;
        self.settle(runtime, result)
    }

    /// Runs the advertised attention observer without changing the active request.
    pub async fn attention_required(&mut self, input: AttentionRequiredInput) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.handles(HookEvent::AttentionRequired),
            "hook did not advertise AttentionRequired"
        );
        let mut runtime = self.take_runtime()?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    self.guest
                        .trogonstack_trogonai_hook_hook()
                        .call_attention_required(accessor, input)
                        .await
                })
                .await??
                .map_err(|error| anyhow::Error::new(ReturnedError(error)))
        })
        .await;
        self.settle(runtime, result)
    }

    /// Runs the advertised turn-start observer without delaying the turn.
    pub async fn turn_start(&mut self, input: TurnStartInput) -> anyhow::Result<()> {
        anyhow::ensure!(self.handles(HookEvent::TurnStart), "hook did not advertise TurnStart");
        let mut runtime = self.take_runtime()?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    self.guest
                        .trogonstack_trogonai_hook_hook()
                        .call_turn_start(accessor, input)
                        .await
                })
                .await??
                .map_err(|error| anyhow::Error::new(ReturnedError(error)))
        })
        .await;
        self.settle(runtime, result)
    }

    /// Runs the advertised session-start observer.
    pub async fn session_start(&mut self, input: SessionStartInput) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.handles(HookEvent::SessionStart),
            "hook did not advertise SessionStart"
        );
        let mut runtime = self.take_runtime()?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    self.guest
                        .trogonstack_trogonai_hook_hook()
                        .call_session_start(accessor, input)
                        .await
                })
                .await??
                .map_err(|error| anyhow::Error::new(ReturnedError(error)))
        })
        .await;
        self.settle(runtime, result)
    }

    /// Runs the advertised session-end observer; the session ends either way.
    pub async fn session_end(&mut self, input: SessionEndInput) -> anyhow::Result<()> {
        anyhow::ensure!(self.handles(HookEvent::SessionEnd), "hook did not advertise SessionEnd");
        let mut runtime = self.take_runtime()?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    self.guest
                        .trogonstack_trogonai_hook_hook()
                        .call_session_end(accessor, input)
                        .await
                })
                .await??
                .map_err(|error| anyhow::Error::new(ReturnedError(error)))
        })
        .await;
        self.settle(runtime, result)
    }

    /// Runs a request preparer; the hook runtime keeps the turn's instructions on an error and
    /// skips a replacement over its size limit.
    pub async fn prepare_request(&mut self, input: PrepareRequestInput) -> anyhow::Result<PrepareRequestAction> {
        anyhow::ensure!(
            self.handles(HookEvent::PrepareRequest),
            "hook did not advertise PrepareRequest"
        );
        let mut runtime = self.take_runtime()?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    self.guest
                        .trogonstack_trogonai_hook_hook()
                        .call_prepare_request(accessor, input)
                        .await
                })
                .await??
                .map_err(|error| anyhow::Error::new(ReturnedError(error)))
        })
        .await;
        self.settle(runtime, result)
    }
}
