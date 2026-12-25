//! The code-mode sandbox, on the native host.
//!
//! Programs run in a QuickJS component, on an embedded wasmtime engine. The
//! component's only ways out are its `host` imports: calling a tool, reading
//! the tool catalogue, and writing a line of console output. This host answers
//! each tool request by handing it back to the core as a [`PendingRequest`],
//! so the sandbox never decides anything about a tool. Console lines are kept
//! as they arrive, so a program stopped for its fuel or its deadline still
//! reports what it printed.
//!
//! Tool calls are async imports, so a program can hold several open at once.
//! Each one reaches the core as a deferrable pause: the core may answer it
//! straight away, or defer it and let the program ask for more. When the guest
//! says it is blocked, and the core has deferred something, the run reports
//! [`ScriptStep::Waiting`] and the core answers whichever call finishes first.
//! Catalogue lookups stay synchronous: the run's thread blocks on them until
//! the core answers or drops the call.
//!
//! A run reads only the inputs the core gives it. Both of its clocks stand
//! still at the run's start time, and its `Math.random` is seeded from the
//! run's seed, so a program given the same answers makes the same calls when
//! it is run again.
//!
//! Each run gets a fresh store on its own thread. Fuel bounds what it computes,
//! a store limit bounds its memory alongside the engine's own limit, and a
//! wall-clock deadline, checked on every epoch tick, bounds how long it may
//! take including the time spent waiting on its calls, less what the core says
//! does not count. The turn's cancel token
//! is checked on the same tick. The epoch only ticks while a run is going, so
//! an idle session pays nothing for the sandbox.
//!
//! Compiling the component and resolving its imports takes on the order of a
//! second, so it starts on a background thread when the sandbox is created and
//! every run waits for that one preparation. A precompiled cache would avoid the wait, but loading one
//! is `unsafe` in wasmtime, which this workspace denies.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_channel::mpsc::{Receiver, Sender, channel};
use futures_channel::oneshot;
use futures_util::StreamExt;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::{
    DeferrableRun, Deferred, PausedRun, PendingRequest, ScriptConsole, ScriptConsoleBuffer, ScriptInputs, ScriptLimits,
    ScriptRequest, ScriptSandbox, ScriptStartError, ScriptStep, ScriptStopError, SearchDetail, ToolAnswer, ToolRequest,
    ToolSearch, WaitingOn, WaitingRun,
};
use wasmtime::component::{Accessor, Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap, UpdateDeadline};
use wasmtime_wasi::{HostMonotonicClock, HostWallClock, WasiCtx, WasiCtxView, WasiView};

use crate::bounded::{EVENT_BACKLOG, send_sleeping};

mod bindings;

use bindings::exports::trogonstack::trogonai_script::runner::RunError;
use bindings::trogonstack::trogonai_script::host as wit;
use bindings::{ScriptSandbox as SandboxWorld, ScriptSandboxPre as SandboxPre};

mod constants;
use constants::{STORE_HEADROOM_BYTES, TICK};

/// Runs model-written programs in the QuickJS component.
#[derive(Clone)]
pub struct WasmScriptSandbox {
    prepared: Arc<Prepared>,
}

struct Prepared {
    engine: Engine,
    /// The component compiled with its imports resolved, once that is done.
    instance: OnceLock<Result<SandboxPre<RunState>, String>>,
}

impl std::fmt::Debug for WasmScriptSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmScriptSandbox")
            .field("compiled", &self.prepared.instance.get().is_some())
            .finish_non_exhaustive()
    }
}

/// Why the sandbox could not be created.
#[derive(Debug, thiserror::Error)]
pub enum SandboxLoadError {
    /// The component file could not be read.
    #[error("could not read the script sandbox component at {path}: {source}")]
    Read {
        /// Where it was looked for.
        path: String,
        /// What reading it said.
        source: std::io::Error,
    },
    /// The engine could not be configured.
    #[error("could not prepare the script engine: {0}")]
    Engine(String),
}

impl WasmScriptSandbox {
    /// A sandbox running the component at `path`.
    ///
    /// Reading the file happens now; compiling it starts on a background
    /// thread, and the first run waits for it.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxLoadError`] when the file cannot be read or the engine
    /// cannot be configured.
    pub fn from_file(path: &Path) -> Result<Self, SandboxLoadError> {
        let bytes = std::fs::read(path).map_err(|source| SandboxLoadError::Read {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_bytes(bytes)
    }

    fn from_bytes(bytes: Vec<u8>) -> Result<Self, SandboxLoadError> {
        let mut config = Config::new();
        config
            .consume_fuel(true)
            .epoch_interruption(true)
            .wasm_component_model_async(true);
        let engine = Engine::new(&config).map_err(|error| SandboxLoadError::Engine(error.to_string()))?;
        let mut linker = Linker::<RunState>::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)
            .map_err(|error| SandboxLoadError::Engine(error.to_string()))?;
        SandboxWorld::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
            .map_err(|error| SandboxLoadError::Engine(error.to_string()))?;
        let prepared = Arc::new(Prepared {
            engine,
            instance: OnceLock::new(),
        });

        let compiling = Arc::clone(&prepared);
        thread::Builder::new()
            .name("trogonai-script-compile".to_owned())
            .spawn(move || {
                let instance = Component::new(&compiling.engine, &bytes)
                    .and_then(|component| linker.instantiate_pre(&component))
                    .and_then(SandboxPre::new)
                    .map_err(|error| format!("the script component did not compile: {error}"));
                let _ = compiling.instance.set(instance);
            })
            .map_err(|error| SandboxLoadError::Engine(error.to_string()))?;
        Ok(Self { prepared })
    }
}

/// The wall clock a program reads: the run's start time, for the whole run.
///
/// A clock that moved would let a program branch on how long its calls took,
/// and a replay would then take a different branch.
struct StoppedWallClock(Duration);

impl StoppedWallClock {
    /// A clock stopped at `inputs`' start time. A start time before the
    /// epoch reads as the epoch, which no host clock reports in practice.
    fn at(inputs: ScriptInputs) -> Self {
        Self(
            inputs
                .started_at()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default(),
        )
    }
}

impl HostWallClock for StoppedWallClock {
    fn resolution(&self) -> Duration {
        Duration::from_millis(1)
    }

    fn now(&self) -> Duration {
        self.0
    }
}

/// The monotonic clock a program reads: zero, for the whole run, for the
/// same reason as [`StoppedWallClock`].
struct StoppedMonotonicClock;

impl HostMonotonicClock for StoppedMonotonicClock {
    fn resolution(&self) -> u64 {
        1_000_000
    }

    fn now(&self) -> u64 {
        0
    }
}

/// What a run's thread tells the core.
enum Event {
    /// The program asked for this, and is told the answer through `reply`.
    Ask { request: ScriptRequest, reply: Reply },
    /// The program has nothing to run until a call it made is answered.
    Blocked,
    /// The program printed this line.
    Console(String),
    /// The program ended.
    Done(Result<String, ScriptStopError>),
}

/// Where the answer to one request goes.
enum Reply {
    /// A lookup: the run's thread is blocked on this channel.
    Blocking(mpsc::SyncSender<ToolAnswer>),
    /// A tool call: the guest awaits this while it runs on.
    Open(oneshot::Sender<ToolAnswer>),
}

struct RunState {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    events: Sender<Event>,
    cancel: CancelToken,
    deadline: Deadline,
}

/// When a run's time is up, which the core moves while the run waits.
///
/// Measured from when the program starts rather than when it was asked for, so
/// waiting for the engine to be compiled costs it nothing.
#[derive(Clone)]
struct Deadline(Arc<Mutex<DeadlineState>>);

struct DeadlineState {
    /// Time the run has, with what the core added to it.
    allowed: Duration,
    started: Option<Instant>,
}

impl Deadline {
    fn of(limits: ScriptLimits) -> Self {
        Self(Arc::new(Mutex::new(DeadlineState {
            allowed: limits.deadline(),
            started: None,
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DeadlineState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(&self) {
        self.lock().started = Some(Instant::now());
    }

    fn extend(&self, by: Duration) {
        let mut state = self.lock();
        state.allowed = state.allowed.saturating_add(by);
    }

    fn passed(&self) -> bool {
        let state = self.lock();
        state.started.is_some_and(|started| started.elapsed() >= state.allowed)
    }
}

impl WasiView for RunState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// Why this host stopped a program from outside it.
#[derive(Debug, thiserror::Error)]
enum HaltError {
    #[error("cancelled")]
    Cancelled,
    #[error("deadline exceeded")]
    Deadline,
    #[error("the core abandoned the run")]
    Abandoned,
}

impl RunState {
    /// Hands `request` to the core and blocks until it answers.
    fn ask(&mut self, request: ScriptRequest) -> wasmtime::Result<Result<String, String>> {
        let (reply, answer) = mpsc::sync_channel(1);
        let asked = Event::Ask {
            request,
            reply: Reply::Blocking(reply),
        };
        if send_sleeping(&mut self.events, asked).is_err() {
            return Err(HaltError::Abandoned.into());
        }
        // A dropped sender means the core stopped this program.
        answer
            .recv()
            .map(as_wit_result)
            .map_err(|_| HaltError::Abandoned.into())
    }
}

fn as_wit_result(answer: ToolAnswer) -> Result<String, String> {
    match answer {
        ToolAnswer::Value(json) => Ok(json),
        ToolAnswer::Refused(message) => Err(message),
    }
}

impl wit::HostWithStore<RunState> for HasSelf<RunState> {
    async fn call_tool(
        accessor: &Accessor<RunState, Self>,
        name: String,
        arguments_json: String,
    ) -> wasmtime::Result<Result<String, String>> {
        let (reply, answer) = oneshot::channel();
        let asked = Event::Ask {
            request: ScriptRequest::CallTool(ToolRequest::new(name, arguments_json)),
            reply: Reply::Open(reply),
        };
        let sent = accessor.with(|mut access| send_sleeping(&mut access.get().events, asked));
        if sent.is_err() {
            return Err(HaltError::Abandoned.into());
        }
        // A dropped sender means the core stopped this program. A guest that
        // stops waiting drops this future instead, and the core's answer then
        // goes nowhere.
        answer.await.map(as_wit_result).map_err(|_| HaltError::Abandoned.into())
    }
}

impl wit::Host for RunState {
    fn blocked(&mut self) -> wasmtime::Result<()> {
        if send_sleeping(&mut self.events, Event::Blocked).is_err() {
            return Err(HaltError::Abandoned.into());
        }
        Ok(())
    }

    fn write_console(&mut self, line: String) -> wasmtime::Result<()> {
        if send_sleeping(&mut self.events, Event::Console(line)).is_err() {
            return Err(HaltError::Abandoned.into());
        }
        Ok(())
    }

    fn list_servers(&mut self) -> wasmtime::Result<Result<String, String>> {
        self.ask(ScriptRequest::ListServers)
    }

    fn search_tools(&mut self, search: wit::ToolSearch) -> wasmtime::Result<Result<String, String>> {
        self.ask(ScriptRequest::SearchTools(ToolSearch {
            query: search.query,
            server: search.server,
            limit: search.limit,
            detail: match search.detail {
                wit::SearchDetail::Name => SearchDetail::Name,
                wit::SearchDetail::Description => SearchDetail::Description,
                wit::SearchDetail::Schema => SearchDetail::Schema,
            },
        }))
    }

    fn describe_tool(&mut self, name: String) -> wasmtime::Result<Result<String, String>> {
        self.ask(ScriptRequest::DescribeTool(name))
    }
}

/// Runs one program to its end on the calling thread, advancing the engine's
/// epoch from a second thread for as long as it runs.
fn run_ticking(
    prepared: &Prepared,
    program: &str,
    limits: ScriptLimits,
    inputs: ScriptInputs,
    cancel: CancelToken,
    events: Sender<Event>,
    deadline: Deadline,
) -> Result<String, ScriptStopError> {
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                prepared.engine.increment_epoch();
                thread::sleep(TICK);
            }
        });
        // The guest's tool calls are futures waiting on the core's answers,
        // so the run drives them here; nothing else runs on this thread.
        let result =
            futures_executor::block_on(run_program(prepared, program, limits, inputs, cancel, events, deadline));
        done.store(true, Ordering::Relaxed);
        result
    })
}

/// Runs one program to its end.
async fn run_program(
    prepared: &Prepared,
    program: &str,
    limits: ScriptLimits,
    inputs: ScriptInputs,
    cancel: CancelToken,
    events: Sender<Event>,
    deadline: Deadline,
) -> Result<String, ScriptStopError> {
    let instance = match prepared.instance.wait() {
        Ok(instance) => instance,
        Err(message) => return Err(ScriptStopError::Engine(message.clone())),
    };
    let state = RunState {
        wasi: WasiCtx::builder()
            .wall_clock(StoppedWallClock::at(inputs))
            .monotonic_clock(StoppedMonotonicClock)
            .build(),
        table: ResourceTable::new(),
        limits: StoreLimitsBuilder::new()
            .memory_size(limits.memory_bytes().saturating_add(STORE_HEADROOM_BYTES))
            .instances(8)
            .tables(8)
            .memories(4)
            .build(),
        events,
        cancel,
        deadline: deadline.clone(),
    };
    deadline.start();
    let mut store = Store::new(&prepared.engine, state);
    store.limiter(|state| &mut state.limits);
    store
        .set_fuel(limits.fuel())
        .map_err(|error| ScriptStopError::Engine(error.to_string()))?;
    store.set_epoch_deadline(1);
    store.epoch_deadline_callback(|context| {
        let state = context.data();
        if state.cancel.is_cancelled() {
            return Err(HaltError::Cancelled.into());
        }
        if state.deadline.passed() {
            return Err(HaltError::Deadline.into());
        }
        Ok(UpdateDeadline::Continue(1))
    });

    let instance: SandboxWorld = instance.instantiate_async(&mut store).await.map_err(stop_from_trap)?;
    let memory_bytes = u64::try_from(limits.memory_bytes()).unwrap_or(u64::MAX);
    let program = program.to_owned();
    let ran = store
        .run_concurrent(async |accessor| {
            instance
                .trogonstack_trogonai_script_runner()
                .call_run(accessor, program, memory_bytes, inputs.seed())
                .await
        })
        .await;
    match ran {
        Ok(Ok(Ok(json))) => Ok(json),
        Ok(Ok(Err(RunError::Threw(message)))) => Err(ScriptStopError::Threw(message)),
        Ok(Ok(Err(RunError::OutOfMemory))) => Err(ScriptStopError::OutOfMemory),
        Ok(Ok(Err(RunError::InvalidResult))) => Err(ScriptStopError::InvalidResult),
        Ok(Err(error)) | Err(error) => Err(stop_from_trap(error)),
    }
}

/// What a trap means for the program that hit it.
fn stop_from_trap(error: wasmtime::Error) -> ScriptStopError {
    if let Some(halt) = error.downcast_ref::<HaltError>() {
        return match halt {
            HaltError::Cancelled | HaltError::Abandoned => ScriptStopError::Cancelled,
            HaltError::Deadline => ScriptStopError::DeadlineExceeded,
        };
    }
    match error.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => ScriptStopError::OutOfFuel,
        Some(Trap::Interrupt) => ScriptStopError::DeadlineExceeded,
        _ => ScriptStopError::Engine(format!("{:#}", error.root_cause())),
    }
}

/// What the core holds between steps of one run: the run's events, the
/// replies it owes for requests it deferred, and what the program printed.
struct Live {
    events: Receiver<Event>,
    deferred: HashMap<u64, oneshot::Sender<ToolAnswer>>,
    next_deferred: u64,
    console: ScriptConsoleBuffer,
    deadline: Deadline,
}

impl Live {
    fn console(&self) -> ScriptConsole {
        self.console.console()
    }
}

impl Live {
    /// Waits for what the run's thread says next.
    async fn next_step(mut self) -> ScriptStep {
        loop {
            match self.events.next().await {
                Some(Event::Ask { request, reply }) => {
                    return match reply {
                        Reply::Blocking(reply) => {
                            ScriptStep::Paused(PendingRequest::new(request, Box::new(Blocking { reply, live: self })))
                        }
                        Reply::Open(reply) => ScriptStep::Paused(PendingRequest::deferrable(
                            request,
                            Box::new(Open { reply, live: self }),
                        )),
                    };
                }
                // The guest is blocked on calls the core already answered;
                // those answers are on their way, so its next word follows.
                Some(Event::Blocked) if self.deferred.is_empty() => {}
                Some(Event::Blocked) => {
                    return ScriptStep::Waiting(WaitingRun::new(Box::new(self)));
                }
                // The guest sends every line; the buffer keeps how the output began
                // and how it is ending, so this host holds no more than the model
                // would be shown.
                Some(Event::Console(line)) => self.console.print(&line),
                Some(Event::Done(Ok(result))) => {
                    return ScriptStep::Finished {
                        result,
                        console: self.console(),
                    };
                }
                Some(Event::Done(Err(stop))) => {
                    return ScriptStep::Stopped {
                        stop,
                        console: self.console(),
                    };
                }
                None => {
                    return ScriptStep::Stopped {
                        stop: ScriptStopError::Engine("the script thread ended without a result".to_owned()),
                        console: self.console(),
                    };
                }
            }
        }
    }
}

/// A run blocked on one lookup.
struct Blocking {
    reply: mpsc::SyncSender<ToolAnswer>,
    live: Live,
}

#[async_trait]
impl PausedRun for Blocking {
    fn extend_deadline(&mut self, by: Duration) {
        self.live.deadline.extend(by);
    }

    async fn resume(self: Box<Self>, answer: ToolAnswer) -> ScriptStep {
        // A run that already ended reports how through its events.
        let _ = self.reply.send(answer);
        self.live.next_step().await
    }
}

/// A run that asked for a tool call and may go on without its answer.
struct Open {
    reply: oneshot::Sender<ToolAnswer>,
    live: Live,
}

#[async_trait]
impl PausedRun for Open {
    fn extend_deadline(&mut self, by: Duration) {
        self.live.deadline.extend(by);
    }

    async fn resume(self: Box<Self>, answer: ToolAnswer) -> ScriptStep {
        // The guest may have stopped waiting for this call; then nobody reads it.
        let _ = self.reply.send(answer);
        self.live.next_step().await
    }
}

#[async_trait]
impl DeferrableRun for Open {
    async fn defer(self: Box<Self>) -> (Deferred, ScriptStep) {
        let Open { reply, mut live } = *self;
        let id = live.next_deferred;
        live.next_deferred += 1;
        live.deferred.insert(id, reply);
        (Deferred::new(id), live.next_step().await)
    }
}

#[async_trait]
impl WaitingOn for Live {
    fn extend_deadline(&mut self, by: Duration) {
        self.deadline.extend(by);
    }

    async fn answer(mut self: Box<Self>, deferred: Deferred, answer: ToolAnswer) -> ScriptStep {
        let Some(reply) = self.deferred.remove(&deferred.id()) else {
            return ScriptStep::Stopped {
                stop: ScriptStopError::Engine("an answer arrived for a call this run never deferred".to_owned()),
                console: self.console(),
            };
        };
        let _ = reply.send(answer);
        self.next_step().await
    }
}

#[async_trait]
impl ScriptSandbox for WasmScriptSandbox {
    async fn start(
        &self,
        program: &str,
        limits: ScriptLimits,
        inputs: ScriptInputs,
        cancel: CancelToken,
    ) -> Result<ScriptStep, ScriptStartError> {
        let (mut events, receiver) = channel(EVENT_BACKLOG);
        let prepared = Arc::clone(&self.prepared);
        let program = program.to_owned();
        let deadline = Deadline::of(limits);
        let kept = deadline.clone();
        thread::Builder::new()
            .name("trogonai-script".to_owned())
            .spawn(move || {
                let done = run_ticking(&prepared, &program, limits, inputs, cancel, events.clone(), kept);
                let _ = send_sleeping(&mut events, Event::Done(done));
            })
            .map_err(|error| ScriptStartError::Unavailable(error.to_string()))?;
        let live = Live {
            events: receiver,
            deferred: HashMap::new(),
            next_deferred: 0,
            console: ScriptConsoleBuffer::default(),
            deadline,
        };
        Ok(live.next_step().await)
    }
}
