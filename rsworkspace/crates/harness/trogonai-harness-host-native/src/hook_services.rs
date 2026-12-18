//! Lifecycle hooks from a `status-hook` WebAssembly component.
//!
//! The component owns what it reports and how; this module is the native
//! host for it. Its one reach outside itself is the `multiplexer` import,
//! which sends lines only to the pane the host was granted and nowhere else.
//! A component that imports anything more is refused before it runs.
//!
//! One instance lives for the whole process on a thread of its own, for the
//! same reasons the language-server component does: the callers are not on
//! an async runtime the engine can drive, and the instance keeps state
//! between calls (the ids of the requests it already sent). Calls are sent
//! to that thread and answered over a channel, so they run one at a time in
//! the order they were made. A trap poisons the instance: every later event
//! is dropped rather than run against state the trap may have torn.
//!
//! Only the observer events are hosted: turn start, turn end, attention,
//! session start and session end. None of them can change what the agent
//! does, so a component that fails, is slow, or never compiled costs at most
//! its deadline and is never the turn's problem. Tool guards and stop
//! handlers, and request preparers, which change what a turn does, are not
//! hosted here.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use trogonai_harness_types::Disposition;
use trogonai_harness_types::TurnPresentationOutcome;

use crate::bounded::Requests;
use crate::embedded_component::{ComponentCode, component_engine_config};
use async_trait::async_trait;
use futures_channel::{mpsc, oneshot};
use futures_util::StreamExt;
use trogonai_harness_contracts::hook as native;
use trogonai_harness_host::{LineSocket, LineSocketError, admissible_line};
use wasmtime::component::{Accessor, Component, HasSelf, Linker};
use wasmtime::{Engine, Store, StoreLimits, StoreLimitsBuilder, UpdateDeadline};

#[allow(missing_docs)]
mod bindings;

use bindings::StatusHook;
use bindings::trogonstack::trogonai_hook::multiplexer::{self, SendError};
use bindings::trogonstack::trogonai_hook::types as wit;

mod constants;
use constants::{EVENT_DEADLINE, HOOK_EVENTS, IMPORTS, MEMORY_BYTES, SHUTDOWN_WAIT, TICK};

/// Why the component could not be prepared.
#[derive(Debug, thiserror::Error)]
pub enum HookLoadError {
    /// The component file could not be read.
    #[error("could not read the hook component at {path}: {source}")]
    Read {
        /// Where it was looked for.
        path: String,
        /// What reading it said.
        source: std::io::Error,
    },
    /// The engine or the thread could not be started.
    #[error("could not prepare the hook component: {0}")]
    Engine(String),
}

/// The one pane a hook may report to, and how to reach it.
///
/// Built by the host from its own environment; the guest only ever sees the
/// pane id and can send lines nowhere but here.
#[derive(Clone)]
pub struct MultiplexerGrant {
    socket_path: PathBuf,
    pane: String,
    socket: Arc<dyn LineSocket>,
    reply_budget: Duration,
}

impl MultiplexerGrant {
    /// A grant to `pane` behind `socket_path`, reached through `socket`, with
    /// each answer waited for at most `reply_budget`.
    #[must_use]
    pub fn new(socket_path: PathBuf, pane: String, socket: Arc<dyn LineSocket>, reply_budget: Duration) -> Self {
        Self {
            socket_path,
            pane,
            socket,
            reply_budget,
        }
    }
}

impl std::fmt::Debug for MultiplexerGrant {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MultiplexerGrant")
            .field("socket_path", &self.socket_path)
            .field("pane", &self.pane)
            .finish_non_exhaustive()
    }
}

/// A loaded hook component.
///
/// Register it for every observer event; it runs only the ones the
/// component advertises and answers the rest at once.
#[derive(Clone)]
pub struct HookComponent {
    inner: Arc<Inner>,
}

struct Inner {
    name: native::HandlerName,
    requests: Requests<Request>,
    retire_after_end: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl std::fmt::Debug for HookComponent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HookComponent")
            .field("name", &self.inner.name)
            .finish_non_exhaustive()
    }
}

impl HookComponent {
    /// The component at `path`, reaching only what `grant` names.
    ///
    /// Reading the file happens now; compiling and instantiating it happen on
    /// the component's own thread, and events sent meanwhile wait for it.
    /// A component that does not compile, imports more than the hook world
    /// allows, or describes itself badly is not an error here: every event
    /// sent to it is dropped.
    ///
    /// Without a grant, `pane` answers none and every `send` answers
    /// `unavailable`.
    ///
    /// # Errors
    ///
    /// Returns [`HookLoadError`] when the file cannot be read or the engine
    /// or its thread cannot be started.
    pub fn from_file(path: &Path, grant: Option<MultiplexerGrant>) -> Result<Self, HookLoadError> {
        let bytes = std::fs::read(path).map_err(|source| HookLoadError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let name = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
        Self::from_bytes(name, bytes, grant)
    }

    /// The component in `bytes`, registered under `name`, reaching only what
    /// `grant` names.
    ///
    /// The same as [`Self::from_file`] once the bytes are in hand, for a
    /// component that ships inside the binary rather than beside it.
    ///
    /// # Errors
    ///
    /// Returns [`HookLoadError::Engine`] when the engine or its thread cannot
    /// be started.
    pub fn from_bytes(
        name: &str,
        code: impl Into<ComponentCode>,
        grant: Option<MultiplexerGrant>,
    ) -> Result<Self, HookLoadError> {
        let code = code.into();
        let engine =
            Engine::new(&component_engine_config()).map_err(|error| HookLoadError::Engine(error.to_string()))?;
        let (requests, receiver) = Requests::new();
        let retire_after_end = Arc::new(AtomicBool::new(false));
        let retire_worker = Arc::clone(&retire_after_end);
        let thread = std::thread::Builder::new()
            .name("trogonai-hook".to_owned())
            .spawn(move || run(&engine, &code, grant, receiver, retire_worker))
            .map_err(|error| HookLoadError::Engine(error.to_string()))?;
        Ok(Self {
            inner: Arc::new(Inner {
                name: handler_name(name),
                requests,
                retire_after_end,
                thread: Mutex::new(Some(thread)),
            }),
        })
    }

    /// Permanently retires this instance after its next session-end callback.
    ///
    /// The process owner arms this before terminal shutdown. Ordinary session
    /// replacement leaves it unarmed so another session can use the instance.
    /// The owner must serialize session-end dispatches and arm before its
    /// terminal dispatch begins.
    pub fn retire_after_session_end(&self) {
        self.inner.retire_after_end.store(true, Ordering::Release);
    }

    /// Stops taking events, lets the ones already sent finish, and waits a
    /// bounded time for the thread to end.
    pub fn shutdown(&self) {
        self.inner.requests.close();
        let thread = self.inner.thread.lock().ok().and_then(|mut thread| thread.take());
        if let Some(thread) = thread {
            let started = Instant::now();
            while !thread.is_finished() && started.elapsed() < SHUTDOWN_WAIT {
                std::thread::sleep(TICK);
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }

    /// Sends `event` to the component's thread and waits until it has run,
    /// been skipped, or been dropped.
    async fn send(&self, event: Event) {
        let (done, finished) = oneshot::channel();
        if self.inner.requests.offer(Request { event, done }) {
            let _ = finished.await;
        }
    }
}

/// The name a component is registered under, from its file name.
///
/// The name has to be known when the handler is registered, before the
/// component has been compiled and could describe itself.
#[expect(clippy::expect_used, reason = "the fixed fallback name is always valid")]
fn handler_name(stem: &str) -> native::HandlerName {
    let stem: String = stem
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(64)
        .collect();
    native::HandlerName::new(format!("component.{stem}"))
        .or_else(|_| native::HandlerName::new("component"))
        .expect("a fixed name is valid")
}

enum Event {
    TurnStart(wit::TurnStartInput),
    PostTurnEnd(wit::PostTurnEndInput),
    AttentionRequired(wit::AttentionRequiredInput),
    SessionStart(wit::SessionStartInput),
    SessionEnd(wit::SessionEndInput),
}

impl Event {
    const fn kind(&self) -> wit::HookEvent {
        match self {
            Self::TurnStart(_) => wit::HookEvent::TurnStart,
            Self::PostTurnEnd(_) => wit::HookEvent::PostTurnEnd,
            Self::AttentionRequired(_) => wit::HookEvent::AttentionRequired,
            Self::SessionStart(_) => wit::HookEvent::SessionStart,
            Self::SessionEnd(_) => wit::HookEvent::SessionEnd,
        }
    }
}

struct Request {
    event: Event,
    done: oneshot::Sender<()>,
}

/// Everything the instance's store holds.
struct HookState {
    limits: StoreLimits,
    deadline: Instant,
    multiplexer: Option<MultiplexerGrant>,
}

impl multiplexer::Host for HookState {
    fn pane(&mut self) -> Option<String> {
        self.multiplexer.as_ref().map(|grant| grant.pane.clone())
    }
}

impl multiplexer::HostWithStore<HookState> for HasSelf<HookState> {
    fn send(accessor: &Accessor<HookState, Self>, line: String) -> impl Future<Output = Result<(), SendError>> + Send {
        let grant = accessor.with(|mut access| access.get().multiplexer.clone());
        async move {
            let grant = grant.ok_or(SendError::Unavailable)?;
            if !admissible_line(&line) {
                return Err(SendError::InvalidLine);
            }
            grant
                .socket
                .exchange(&grant.socket_path, &line, grant.reply_budget)
                .await
                .map_err(|error| match error {
                    LineSocketError::Unsupported => SendError::Unavailable,
                    LineSocketError::NotConnected(_) => SendError::NotConnected,
                    LineSocketError::Failed(_) => SendError::Failed,
                })
        }
    }
}

/// The component thread: one instance, events in order.
fn run(
    engine: &Engine,
    code: &ComponentCode,
    grant: Option<MultiplexerGrant>,
    mut requests: mpsc::Receiver<Request>,
    retire_after_end: Arc<AtomicBool>,
) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_time().build() else {
        // Dropping the queue answers every waiting caller.
        return;
    };
    let ticking = Arc::new(AtomicBool::new(true));
    let ticker = {
        let engine = engine.clone();
        let ticking = Arc::clone(&ticking);
        std::thread::Builder::new()
            .name("trogonai-hook-epoch".to_owned())
            .spawn(move || {
                while ticking.load(Ordering::Relaxed) {
                    std::thread::sleep(TICK);
                    engine.increment_epoch();
                }
            })
            .ok()
    };
    runtime.block_on(async {
        let mut instance = Instance::start(engine, code, grant).await;
        while let Some(Request { event, done }) = requests.next().await {
            let retire = matches!(&event, Event::SessionEnd(_)) && retire_after_end.load(Ordering::Acquire);
            if let Some(running) = instance.as_mut()
                && running.events.contains(&event.kind())
                && !running.run(event).await
            {
                instance = None;
            }
            if retire {
                // A detached turn may still own a sender after pane release.
                // Discard its queued calls before acknowledging the final end.
                requests.close();
                drop(requests);
                let _ = done.send(());
                break;
            }
            let _ = done.send(());
        }
    });
    ticking.store(false, Ordering::Relaxed);
    if let Some(ticker) = ticker {
        let _ = ticker.join();
    }
}

/// Whether every import `component` declares is one the hook world allows.
fn admissible_imports(engine: &Engine, component: &Component) -> bool {
    component
        .component_type()
        .imports(engine)
        .all(|(name, _)| IMPORTS.contains(&name))
}

struct Instance {
    store: Store<HookState>,
    guest: StatusHook,
    events: Vec<wit::HookEvent>,
}

impl Instance {
    async fn start(engine: &Engine, code: &ComponentCode, grant: Option<MultiplexerGrant>) -> Option<Self> {
        let component = code.load(engine).ok()?;
        if !admissible_imports(engine, &component) {
            return None;
        }
        let mut linker = Linker::<HookState>::new(engine);
        multiplexer::add_to_linker::<HookState, HasSelf<HookState>>(&mut linker, |state| state).ok()?;
        let mut store = Store::new(
            engine,
            HookState {
                limits: StoreLimitsBuilder::new()
                    .memory_size(MEMORY_BYTES)
                    .instances(8)
                    .tables(8)
                    .memories(4)
                    .build(),
                deadline: Instant::now() + EVENT_DEADLINE,
                multiplexer: grant,
            },
        );
        store.limiter(|state| &mut state.limits);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|store| {
            if Instant::now() >= store.data().deadline {
                return Err(wasmtime::Error::msg("hook component exceeded its deadline"));
            }
            Ok(UpdateDeadline::Yield(1))
        });
        let guest = StatusHook::instantiate_async(&mut store, &component, &linker)
            .await
            .ok()?;
        store.data_mut().deadline = Instant::now() + EVENT_DEADLINE;
        let registration = store
            .run_concurrent(async |accessor| guest.trogonstack_trogonai_hook_hook().call_describe(accessor).await)
            .await
            .ok()?
            .ok()?;
        native::HandlerName::new(registration.name).ok()?;
        let events = registration.events;
        let mut seen = std::collections::BTreeSet::new();
        if events.is_empty() || events.len() > HOOK_EVENTS || !events.iter().all(|event| seen.insert(*event as u8)) {
            return None;
        }
        Some(Self { store, guest, events })
    }

    /// Runs one event. False when the instance trapped or ran out of time,
    /// and so must not run again; a handler that returned an error is still
    /// sound.
    async fn run(&mut self, event: Event) -> bool {
        self.store.data_mut().deadline = Instant::now() + EVENT_DEADLINE;
        let hook = self.guest.trogonstack_trogonai_hook_hook();
        let outcome = self
            .store
            .run_concurrent(async |accessor| match event {
                Event::TurnStart(input) => hook.call_turn_start(accessor, input).await,
                Event::PostTurnEnd(input) => hook.call_post_turn_end(accessor, input).await,
                Event::AttentionRequired(input) => hook.call_attention_required(accessor, input).await,
                Event::SessionStart(input) => hook.call_session_start(accessor, input).await,
                Event::SessionEnd(input) => hook.call_session_end(accessor, input).await,
            })
            .await;
        matches!(outcome, Ok(Ok(_)))
    }
}

impl native::Hook for HookComponent {
    fn name(&self) -> &native::HandlerName {
        &self.inner.name
    }
}

fn failed(message: &str) -> native::HandlerError {
    native::HandlerError::Failed {
        message: message.to_owned(),
    }
}

fn invocation(input: native::Invocation) -> Result<wit::Invocation, native::HandlerError> {
    let kind = match input.scope.kind() {
        native::ScopeKind::Interactive => wit::ScopeKind::Interactive,
        native::ScopeKind::Ask => wit::ScopeKind::Ask,
        native::ScopeKind::Acp => wit::ScopeKind::Acp,
        native::ScopeKind::Subagent => wit::ScopeKind::Subagent(
            input
                .scope
                .ordinal()
                .ok_or_else(|| failed("component hooks require a numbered subagent scope"))?,
        ),
    };
    Ok(wit::Invocation {
        scope: wit::Scope {
            kind,
            workspace_root: input
                .scope
                .workspace_root()
                .to_str()
                .ok_or_else(|| failed("non-UTF8 hook workspace"))?
                .to_owned(),
            session: input.scope.session().map(ToString::to_string),
        },
        turn: input.turn.map(|turn| turn.get()),
    })
}

const fn disposition(value: trogonai_harness_types::Disposition) -> wit::Disposition {
    match value {
        Disposition::Completed => wit::Disposition::Completed,
        Disposition::LengthLimited => wit::Disposition::LengthLimited,
        Disposition::Interrupted => wit::Disposition::Interrupted,
        Disposition::ProviderFailure => wit::Disposition::ProviderFailure,
        Disposition::InvalidCompletion => wit::Disposition::InvalidCompletion,
    }
}

#[async_trait]
impl native::TurnStartHandler for HookComponent {
    async fn run(&self, input: native::TurnStartInput) -> Result<(), native::HandlerError> {
        let invocation = invocation(input.invocation)?;
        self.send(Event::TurnStart(wit::TurnStartInput { invocation })).await;
        Ok(())
    }
}

#[async_trait]
impl native::PostTurnEndHandler for HookComponent {
    async fn run(&self, input: native::PostTurnEndInput) -> Result<(), native::HandlerError> {
        let invocation = invocation(input.invocation)?;
        self.send(Event::PostTurnEnd(wit::PostTurnEndInput {
            invocation,
            outcome: match input.outcome {
                TurnPresentationOutcome::Completed => wit::TurnPresentationOutcome::Completed,
                TurnPresentationOutcome::Interrupted => wit::TurnPresentationOutcome::Interrupted,
                TurnPresentationOutcome::Failed => wit::TurnPresentationOutcome::Failed,
                TurnPresentationOutcome::Paused => wit::TurnPresentationOutcome::Paused,
            },
            provider_disposition: input.provider_disposition.map(disposition),
        }))
        .await;
        Ok(())
    }
}

#[async_trait]
impl native::AttentionRequiredHandler for HookComponent {
    async fn run(&self, input: native::AttentionRequiredInput) -> Result<(), native::HandlerError> {
        let invocation = invocation(input.invocation)?;
        self.send(Event::AttentionRequired(wit::AttentionRequiredInput {
            invocation,
            kind: match input.kind {
                native::AttentionKind::Permission => wit::AttentionKind::Permission,
                native::AttentionKind::Question => wit::AttentionKind::Question,
                native::AttentionKind::RouteRecovery => wit::AttentionKind::RouteRecovery,
            },
        }))
        .await;
        Ok(())
    }
}

#[async_trait]
impl native::SessionStartHandler for HookComponent {
    async fn run(&self, input: native::SessionStartInput) -> Result<(), native::HandlerError> {
        let invocation = invocation(input.invocation)?;
        self.send(Event::SessionStart(wit::SessionStartInput {
            invocation,
            resumable: input.resumable,
        }))
        .await;
        Ok(())
    }
}

#[async_trait]
impl native::SessionEndHandler for HookComponent {
    async fn run(&self, input: native::SessionEndInput) -> Result<(), native::HandlerError> {
        let invocation = invocation(input.invocation)?;
        self.send(Event::SessionEnd(wit::SessionEndInput { invocation })).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
