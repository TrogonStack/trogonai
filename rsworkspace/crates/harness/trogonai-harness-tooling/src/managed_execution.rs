//! Registry and authority boundary for commands managed beyond one tool response.
//!
//! The registry owns live process authority. Terminal entries are compacted to
//! contract tombstones only after output delivery has no outstanding owner, so
//! retained history can never be mistaken for something that can still be stopped.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::{Either, select};
use serde_json::Value;
use trogonai_harness_contracts::CommandEnvironment;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, PipelineSpawn, Timer};
use trogonai_harness_permissions::command_effect::TargetOs;

use crate::command_admission::{CommandContext, CommandExecutionAuthority};
use crate::command_artifact::CommandArtifacts;
use crate::command_contract::{CommandStatus, RunCommandResult};
use crate::command_execution::Machine;
use crate::command_output::Stream;
use crate::command_replay::{Capture, ReplaySpoolFile, ReplaySpoolStore, SPOOL_SUFFIX, SpoolError};
use crate::command_route::{
    PreparedCommand, RouteSettings, RoutedRunError, execute_prepared_command, prepare_authorized_route,
};
use crate::direct_execution::RunWatcher;
use crate::direct_output::{CallbackProjection, Delivery};
use crate::direct_run::{RunDeadline, now_ms};
use crate::managed_execution_contract::{
    self as contract, Admission, Backend, CancellationDecision, CancellationPoint, CompletionBarrier, DeliveryState,
    Event, Persistence, Presentation, State, TerminalState, Tombstone,
};

mod constants;
use constants::{CAPTURED_STOP_SETTLE_TIMEOUT, POLL_INTERVAL};
mod retained;
use retained::RetainedOutput;

type WorkerFuture =
    Pin<Box<dyn Future<Output = Result<crate::command_route::RoutedCommandResult, RoutedRunError>> + Send>>;

struct CapturedWorker {
    entry: Arc<Entry>,
    route: PreparedCommand,
    artifacts: Option<Arc<dyn CommandArtifacts>>,
    spawn: Arc<dyn PipelineSpawn>,
    clock: Arc<dyn Clock>,
    target_os: TargetOs,
    max_output_bytes: usize,
    timeout_ms: Option<u64>,
}

/// A callback that observes accepted output without owning its storage.
pub type OutputChunkCallback = Arc<dyn Fn(Stream, &[u8]) -> Result<(), String> + Send + Sync + 'static>;

/// Everything needed to publish one captured command.
#[derive(Clone)]
pub struct StartCapturedInput {
    /// Stable identity used for idempotent admission.
    pub execution_id: String,
    /// Command text covered by `authority`.
    pub command: String,
    /// Resolved working directory covered by `authority`.
    pub cwd: String,
    /// Environment covered by `authority`.
    pub environment: CommandEnvironment,
    /// Revalidated permission to run this exact request.
    pub authority: CommandExecutionAuthority,
    /// Most output retained for direct delivery.
    pub max_output_bytes: usize,
    /// Optional process deadline.
    pub timeout_ms: Option<u64>,
    /// Optional callback for output accepted by the managed run.
    pub on_output_chunk: Option<OutputChunkCallback>,
    /// Where this run's replay bytes are spooled, when a session offers a place.
    ///
    /// A run given nowhere of its own spools into the runtime's store, which
    /// lives and dies with the process: its output is deliverable while the
    /// process is up and gone afterwards. A session that wants the output
    /// readable by a later one hands its own store in here.
    pub replay_capability: Option<Arc<dyn ReplaySpoolStore>>,
    /// Where output too large to hand back is written, when anywhere is.
    pub artifacts: Option<Arc<dyn CommandArtifacts>>,
    /// Initial observation window.
    pub yield_time_ms: u32,
    /// Cancellation of the caller before publication.
    pub cancel_flag: Option<Arc<AtomicBool>>,
}

impl fmt::Debug for StartCapturedInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StartCapturedInput")
            .field("execution_id", &self.execution_id)
            .field("command", &self.command)
            .field("cwd", &self.cwd)
            .field("environment", &self.environment)
            .field("authority", &self.authority)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("timeout_ms", &self.timeout_ms)
            .field("yield_time_ms", &self.yield_time_ms)
            .finish_non_exhaustive()
    }
}

/// Monotonic position in a TTY output stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TtyCursor {
    /// Restart generation, beginning at one.
    pub segment: u64,
    /// Byte position in that generation.
    pub offset: u64,
}

impl Default for TtyCursor {
    fn default() -> Self {
        Self { segment: 1, offset: 0 }
    }
}

impl TtyCursor {
    fn validate(self) -> Result<(), ManagedExecutionError> {
        if self.segment == 0 {
            Err(ManagedExecutionError::InvalidTtyCursor)
        } else {
            Ok(())
        }
    }
}

/// One observation supplied by the owner of a TTY process.
#[derive(Clone)]
pub struct TtyUpdate {
    /// Stable managed identity.
    pub execution_id: String,
    /// Command displayed for this process.
    pub command: String,
    /// Working directory, when known.
    pub cwd: Option<String>,
    /// Latest lifecycle observation.
    pub state: SnapshotState,
    /// Newly displayable bytes.
    pub output: Vec<u8>,
    /// Raw bytes used for replay when they differ from the display.
    pub replay_output: Option<Vec<u8>>,
    /// Cursor after applying this update.
    pub next_cursor: Option<TtyCursor>,
    /// Whether output may have been missed.
    pub output_incomplete: bool,
    /// Backend error name, when one was observed.
    pub error_name: Option<String>,
    /// Most output retained for direct delivery.
    pub max_output_bytes: usize,
    /// Whether a running response has already escaped.
    pub published_running: bool,
    /// Whether admission capacity was reserved before registration.
    pub capacity_reserved: bool,
    /// Where this run's replay bytes are spooled, when a session offers a place.
    ///
    /// Carries the same meaning it does on [`StartCapturedInput`]: a TTY run
    /// registered without one replays only for as long as the process lives.
    pub replay_capability: Option<Arc<dyn ReplaySpoolStore>>,
}

impl fmt::Debug for TtyUpdate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TtyUpdate")
            .field("execution_id", &self.execution_id)
            .field("command", &self.command)
            .field("cwd", &self.cwd)
            .field("state", &self.state)
            .field("output", &self.output)
            .field("replay_output", &self.replay_output)
            .field("next_cursor", &self.next_cursor)
            .field("output_incomplete", &self.output_incomplete)
            .field("error_name", &self.error_name)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("published_running", &self.published_running)
            .field("capacity_reserved", &self.capacity_reserved)
            .finish_non_exhaustive()
    }
}

/// Public lifecycle projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotState {
    /// The run may still change.
    Running,
    /// The run completed naturally.
    Completed(CommandStatus),
    /// The run completed after a stop request.
    Stopped(Option<CommandStatus>),
    /// The live backend disappeared.
    Lost,
}

/// One delivery-safe observation of a managed run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Stable managed identity.
    pub execution_id: String,
    /// Command text.
    pub command: String,
    /// Working directory.
    pub cwd: String,
    /// Whether another call can still find this entry.
    pub retained: bool,
    /// Public lifecycle.
    pub state: SnapshotState,
    /// Output transport.
    pub backend: Backend,
    /// Requested lifetime.
    pub persistence: Persistence,
    /// Exactly the suffix not previously committed.
    pub output_delta: Vec<u8>,
    /// Whether direct output was truncated.
    pub output_truncated: bool,
    /// Whether output may be missing.
    pub output_incomplete: bool,
    /// Measured duration.
    pub duration_ms: Option<u64>,
    /// Opaque replay handle.
    pub output_file: Option<String>,
    /// Framed replay size.
    pub output_framed_bytes: usize,
    /// Total standard-output bytes.
    pub stdout_bytes: usize,
    /// Total standard-error bytes.
    pub stderr_bytes: usize,
    /// Backend error name.
    pub error_name: Option<String>,
}

/// A snapshot and its exclusive delivery claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSnapshot {
    /// Observation protected by the reservation.
    pub snapshot: Snapshot,
    /// Claim settled by commit or cancellation.
    pub reservation_id: u64,
}

/// Extracts the output suffix from a model-facing snapshot encoding.
#[must_use]
pub fn model_output_delta(encoded: &[u8]) -> Option<Vec<u8>> {
    let Value::Object(object) = serde_json::from_slice(encoded).ok()? else {
        return None;
    };
    object
        .get("output_delta")
        .and_then(Value::as_str)
        .map(|value| value.as_bytes().to_vec())
}

/// One non-terminal item shown by list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    /// Stable managed identity.
    pub execution_id: String,
    /// Command text.
    pub command: String,
    /// Current public lifecycle.
    pub state: SnapshotState,
    /// Output transport.
    pub backend: Backend,
    /// Requested lifetime.
    pub persistence: Persistence,
}

/// A named refusal from the managed registry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManagedExecutionError {
    /// The requested execution does not exist.
    #[error("the managed execution does not exist")]
    ExecutionNotFound,
    /// Another waiter owns this execution's delivery suffix.
    #[error("the managed execution is busy")]
    ExecutionBusy,
    /// A reused identity describes different work.
    #[error("the managed identity already names different work")]
    ExecutionIdentityConflict,
    /// Live capacity has been exhausted.
    #[error("managed execution capacity is exhausted")]
    ExecutionCapacityExceeded,
    /// Shutdown has started.
    #[error("the managed runtime is stopping")]
    RuntimeStopping,
    /// A capacity token was not outstanding.
    #[error("no TTY capacity reservation is outstanding")]
    InvalidCapacityReservation,
    /// A TTY update targeted a captured execution or retained tombstone.
    #[error("the managed execution has another backend")]
    InvalidBackend,
    /// The effect belongs to the TTY owner.
    #[error("this effect must be performed by the TTY owner")]
    TtyEffectRequired,
    /// The cursor is zero or moved backwards.
    #[error("the TTY cursor is invalid")]
    InvalidTtyCursor,
    /// The initial observation window is too large.
    #[error("the requested yield time is invalid")]
    InvalidYieldTime,
    /// The wait ceiling is too large.
    #[error("the requested wait ceiling is invalid")]
    InvalidWaitCeiling,
    /// This waiter was displaced by another effect.
    #[error("the wait was preempted")]
    WaitPreempted,
    /// The caller stopped waiting.
    #[error("the wait was cancelled")]
    Cancelled,
    /// The reservation does not belong to the caller.
    #[error("the delivery reservation is unknown")]
    UnknownReservation,
    /// Delivery accounting disagreed with retained output.
    #[error("the output range is invalid")]
    InvalidOutputRange,
    /// The authorized route could not be prepared.
    #[error("the command route could not be prepared: {0}")]
    Route(String),
    /// This host has no captured process runner.
    #[error("managed captured execution is unavailable")]
    ManagedExecutionUnavailable,
}

#[derive(Debug)]
enum BackendState {
    Captured,
    Tty { cursor: TtyCursor },
    Tombstone(Tombstone),
}

struct EntryData {
    execution_id: String,
    command: String,
    cwd: String,
    environment: CommandEnvironment,
    max_output_bytes: usize,
    timeout_ms: Option<u64>,
    backend: Backend,
    persistence: Persistence,
    backend_state: BackendState,
    state: State,
    barrier: CompletionBarrier,
    output: RetainedOutput,
    capture: Option<Capture>,
    output_handle: Option<String>,
    output_framed_bytes: usize,
    stdout_bytes: usize,
    stderr_bytes: usize,
    output_truncated: bool,
    output_incomplete: bool,
    delivery: DeliveryState,
    active_waiter: Option<u64>,
    preempted_waiter: Option<u64>,
    result: Option<RunCommandResult>,
    error_name: Option<String>,
    cancel: CancelToken,
    force_cancel: CancelToken,
    published_running: bool,
    tombstone_sequence: u64,
    worker: Option<WorkerFuture>,
    callback: Option<OutputChunkCallback>,
    artifacts: Option<Arc<dyn CommandArtifacts>>,
}

struct Entry {
    data: Mutex<EntryData>,
}

impl Entry {
    fn lock(&self) -> MutexGuard<'_, EntryData> {
        self.data.lock().expect("managed entry lock poisoned")
    }
}

#[derive(Default)]
struct ReplayState {
    next: u64,
    files: HashMap<String, Vec<u8>>,
}

/// Ephemeral replay storage owned by a runtime.
#[derive(Default)]
pub struct ReplayStore {
    state: Mutex<ReplayState>,
}

struct ReplayFile {
    store: Arc<ReplayStore>,
    name: String,
}

#[async_trait]
impl ReplaySpoolFile for ReplayFile {
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), SpoolError> {
        self.store
            .state
            .lock()
            .expect("replay store poisoned")
            .files
            .get_mut(&self.name)
            .ok_or(SpoolError::NotFound)?
            .extend_from_slice(bytes);
        Ok(())
    }

    async fn sync(&mut self) -> Result<(), SpoolError> {
        Ok(())
    }

    async fn size_bytes(&mut self) -> Result<usize, SpoolError> {
        self.store
            .state
            .lock()
            .expect("replay store poisoned")
            .files
            .get(&self.name)
            .map(Vec::len)
            .ok_or(SpoolError::NotFound)
    }

    async fn read_range(&mut self, offset: usize, len: usize) -> Result<Vec<u8>, SpoolError> {
        let state = self.store.state.lock().expect("replay store poisoned");
        let bytes = state.files.get(&self.name).ok_or(SpoolError::NotFound)?;
        let start = offset.min(bytes.len());
        let end = start.saturating_add(len).min(bytes.len());
        Ok(bytes[start..end].to_vec())
    }
}

#[async_trait]
impl ReplaySpoolStore for Arc<ReplayStore> {
    async fn create_spool(
        &self,
    ) -> Result<(trogonai_harness_types::ArtifactHandle, Box<dyn ReplaySpoolFile>), SpoolError> {
        let name = {
            let mut state = self.state.lock().expect("replay store poisoned");
            state.next = state.next.wrapping_add(1).max(1);
            let name = format!("trogonai-managed-replay-{}{SPOOL_SUFFIX}", state.next);
            state.files.insert(name.clone(), Vec::new());
            name
        };
        let handle = trogonai_harness_types::ArtifactHandle::new(name.clone(), SPOOL_SUFFIX)
            .map_err(|_| SpoolError::Refused("the generated replay name is invalid".to_owned()))?;
        Ok((
            handle,
            Box::new(ReplayFile {
                store: Arc::clone(self),
                name,
            }),
        ))
    }

    async fn open_spool(
        &self,
        handle: &trogonai_harness_types::ArtifactHandle,
    ) -> Result<Box<dyn ReplaySpoolFile>, SpoolError> {
        if !self
            .state
            .lock()
            .expect("replay store poisoned")
            .files
            .contains_key(handle.as_str())
        {
            return Err(SpoolError::NotFound);
        }
        Ok(Box::new(ReplayFile {
            store: Arc::clone(self),
            name: handle.as_str().to_owned(),
        }))
    }

    async fn rename(
        &self,
        from: &trogonai_harness_types::ArtifactHandle,
        to: &trogonai_harness_types::ArtifactHandle,
    ) -> Result<(), SpoolError> {
        let mut state = self.state.lock().expect("replay store poisoned");
        let bytes = state.files.remove(from.as_str()).ok_or(SpoolError::NotFound)?;
        state.files.insert(to.as_str().to_owned(), bytes);
        Ok(())
    }

    async fn delete(&self, handle: &trogonai_harness_types::ArtifactHandle) -> Result<(), SpoolError> {
        self.state
            .lock()
            .expect("replay store poisoned")
            .files
            .remove(handle.as_str())
            .map(|_| ())
            .ok_or(SpoolError::NotFound)
    }

    async fn has_indeterminate_entry(&self, handle: &trogonai_harness_types::ArtifactHandle) -> bool {
        self.state
            .lock()
            .expect("replay store poisoned")
            .files
            .contains_key(handle.as_str())
    }
}

struct RuntimeData {
    entries: HashMap<String, Arc<Entry>>,
    next_reservation_id: u64,
    next_generated_id: u64,
    next_tombstone_sequence: u64,
    shutting_down: bool,
    pending_admissions: usize,
}

/// Registry of live managed executions.
pub struct Runtime {
    data: Mutex<RuntimeData>,
    spawn: Option<Arc<dyn PipelineSpawn>>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    target_os: TargetOs,
    replay_store: Arc<ReplayStore>,
}

impl Runtime {
    /// Creates a registry around the process and time capabilities it may retain.
    #[must_use]
    pub fn init(
        spawn: Option<Arc<dyn PipelineSpawn>>,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        target_os: TargetOs,
    ) -> Self {
        Self {
            data: Mutex::new(RuntimeData {
                entries: HashMap::new(),
                next_reservation_id: 1,
                next_generated_id: 1,
                next_tombstone_sequence: 1,
                shutting_down: false,
                pending_admissions: 0,
            }),
            spawn,
            clock,
            timer,
            target_os,
            replay_store: Arc::new(ReplayStore::default()),
        }
    }

    /// Whether a captured process backend was configured for this runtime.
    #[must_use]
    pub fn has_captured_backend(&self) -> bool {
        self.spawn.is_some()
    }

    /// Generates a provider-independent shell identity.
    pub fn generated_id(&self) -> String {
        let mut data = self.data.lock().expect("managed runtime lock poisoned");
        let value = data.next_generated_id;
        data.next_generated_id = data.next_generated_id.wrapping_add(1).max(1);
        format!("shell-{value}")
    }

    /// Returns the ephemeral store behind replay handles.
    #[must_use]
    pub fn replay_store(&self) -> Arc<ReplayStore> {
        Arc::clone(&self.replay_store)
    }

    /// Admits and starts a captured execution, or observes the existing identical one.
    pub async fn start_captured(&self, input: StartCapturedInput) -> Result<PreparedSnapshot, ManagedExecutionError> {
        if input.yield_time_ms > contract::MAX_YIELD_TIME_MS {
            return Err(ManagedExecutionError::InvalidYieldTime);
        }
        let presentation = contract::initial_presentation(input.yield_time_ms);
        let existing = {
            let data = self.data.lock().expect("managed runtime lock poisoned");
            if data.shutting_down {
                return Err(ManagedExecutionError::RuntimeStopping);
            }
            data.entries.get(&input.execution_id).cloned()
        };
        if let Some(entry) = existing {
            if !matches_captured_input(&entry.lock(), &input) {
                return Err(ManagedExecutionError::ExecutionIdentityConflict);
            }
            return self.prepare_snapshot_for_entry(&entry);
        }

        let spawn = self
            .spawn
            .clone()
            .ok_or(ManagedExecutionError::ManagedExecutionUnavailable)?;
        // Compare against the context captured by the grant. Deriving it again from
        // the request would let permission for one command authorize another.
        let command_context = authority_context(&input.authority).clone();
        if command_context.command != input.command
            || command_context.resolved_cwd != input.cwd
            || command_context.environment != input.environment
        {
            return Err(ManagedExecutionError::ExecutionIdentityConflict);
        }
        let route = prepare_authorized_route(&Tracer::disabled(), &command_context, &input.authority, self.target_os)
            .map_err(|error| ManagedExecutionError::Route(error.to_string()))?;

        let entry = {
            let mut data = self.data.lock().expect("managed runtime lock poisoned");
            let live = live_count(&data) + data.pending_admissions;
            if contract::decide_admission(live) == Admission::CapacityExhausted {
                return Err(ManagedExecutionError::ExecutionCapacityExceeded);
            }
            evict_oldest_tombstone(&mut data);
            let capture_store: Arc<dyn ReplaySpoolStore> = input
                .replay_capability
                .clone()
                .unwrap_or_else(|| Arc::new(Arc::clone(&self.replay_store)));
            let entry = Arc::new(Entry {
                data: Mutex::new(EntryData {
                    execution_id: input.execution_id.clone(),
                    command: input.command.clone(),
                    cwd: input.cwd.clone(),
                    environment: input.environment.clone(),
                    max_output_bytes: input.max_output_bytes,
                    timeout_ms: input.timeout_ms,
                    backend: Backend::Captured,
                    persistence: Persistence::Process,
                    backend_state: BackendState::Captured,
                    state: State::Starting,
                    barrier: CompletionBarrier::default(),
                    output: RetainedOutput::new(input.max_output_bytes),
                    capture: Some(Capture::new(input.max_output_bytes, Some(capture_store))),
                    output_handle: None,
                    output_framed_bytes: 0,
                    stdout_bytes: 0,
                    stderr_bytes: 0,
                    output_truncated: false,
                    output_incomplete: false,
                    delivery: DeliveryState::default(),
                    active_waiter: None,
                    preempted_waiter: None,
                    result: None,
                    error_name: None,
                    cancel: CancelToken::new(),
                    force_cancel: CancelToken::new(),
                    published_running: false,
                    tombstone_sequence: 0,
                    worker: None,
                    callback: input.on_output_chunk.clone(),
                    artifacts: input.artifacts.clone(),
                }),
            });
            data.entries.insert(input.execution_id.clone(), Arc::clone(&entry));
            entry
        };

        entry.lock().worker = Some(captured_worker(CapturedWorker {
            entry: Arc::clone(&entry),
            route,
            artifacts: input.artifacts.clone(),
            spawn,
            clock: Arc::clone(&self.clock),
            target_os: command_context.target_os,
            max_output_bytes: input.max_output_bytes,
            timeout_ms: input.timeout_ms,
        }));
        apply_event(&mut entry.lock(), Event::ChildStarted);

        match presentation {
            Presentation::ReturnRunning => {
                let prepared = self.prepare_snapshot_for_entry(&entry)?;
                entry.lock().published_running = true;
                Ok(prepared)
            }
            Presentation::ObserveInitially => {
                let started = self.clock.elapsed();
                loop {
                    if entry.lock().state.is_terminal() {
                        break;
                    }
                    if input
                        .cancel_flag
                        .as_ref()
                        .is_some_and(|flag| flag.load(Ordering::SeqCst))
                    {
                        match contract::cancellation_decision(CancellationPoint::AfterSpawnBeforePublication) {
                            CancellationDecision::StopAndJoinUnpublished => entry.lock().cancel.cancel(),
                            CancellationDecision::NoProcessEffect | CancellationDecision::DetachWaiter => {
                                unreachable!("the initial result has not been published")
                            }
                        }
                        self.drive_worker_to_completion(&entry).await;
                        let identity = entry.lock().execution_id.clone();
                        let mut runtime = self.data.lock().expect("managed runtime lock poisoned");
                        if runtime
                            .entries
                            .get(&identity)
                            .is_some_and(|stored| Arc::ptr_eq(stored, &entry))
                        {
                            runtime.entries.remove(&identity);
                        }
                        return Err(ManagedExecutionError::Cancelled);
                    }
                    if elapsed_since(self.clock.elapsed(), started)
                        >= Duration::from_millis(u64::from(input.yield_time_ms))
                    {
                        break;
                    }
                    self.drive_worker_tick(&entry).await;
                }
                let prepared = self.prepare_snapshot_for_entry(&entry)?;
                if !entry.lock().state.is_terminal() {
                    entry.lock().published_running = true;
                }
                Ok(prepared)
            }
        }
    }

    /// Registers a TTY execution or applies an idempotent update to one.
    pub async fn register_tty(&self, input: TtyUpdate) -> Result<PreparedSnapshot, ManagedExecutionError> {
        input.next_cursor.unwrap_or_default().validate()?;
        let existing = {
            let mut data = self.data.lock().expect("managed runtime lock poisoned");
            if data.shutting_down {
                return Err(ManagedExecutionError::RuntimeStopping);
            }
            if let Some(existing) = data.entries.get(&input.execution_id).cloned() {
                if input.capacity_reserved && data.pending_admissions != 0 {
                    data.pending_admissions -= 1;
                }
                Some(existing)
            } else {
                None
            }
        };
        if let Some(entry) = existing {
            self.apply_tty_update(&entry, &input).await?;
            return self.prepare_snapshot_for_entry(&entry);
        }

        {
            let mut data = self.data.lock().expect("managed runtime lock poisoned");
            if input.capacity_reserved {
                if data.pending_admissions == 0 {
                    return Err(ManagedExecutionError::InvalidCapacityReservation);
                }
            } else if contract::decide_admission(live_count(&data) + data.pending_admissions)
                == Admission::CapacityExhausted
            {
                return Err(ManagedExecutionError::ExecutionCapacityExceeded);
            }
            if !input.capacity_reserved {
                data.pending_admissions += 1;
            }
        }

        let replay = input.replay_output.as_deref().unwrap_or(&input.output);
        let capture_store: Arc<dyn ReplaySpoolStore> = input
            .replay_capability
            .clone()
            .unwrap_or_else(|| Arc::new(Arc::clone(&self.replay_store)));
        let mut capture = Capture::new(input.max_output_bytes, Some(capture_store));
        if !replay.is_empty() {
            capture.append_accepted(Stream::Stdout, replay).await;
        }
        let mut output = RetainedOutput::new(input.max_output_bytes);
        let output_truncated = output.append(&input.output);
        let state = state_from_snapshot(input.state);
        let entry = Arc::new(Entry {
            data: Mutex::new(EntryData {
                execution_id: input.execution_id.clone(),
                command: input.command.clone(),
                cwd: input.cwd.clone().unwrap_or_default(),
                environment: CommandEnvironment::Legacy,
                max_output_bytes: input.max_output_bytes,
                timeout_ms: None,
                backend: Backend::Tty,
                persistence: Persistence::Session,
                backend_state: BackendState::Tty {
                    cursor: input.next_cursor.unwrap_or_default(),
                },
                state,
                barrier: barrier_for_state(state),
                output,
                capture: Some(capture),
                output_handle: None,
                output_framed_bytes: 0,
                stdout_bytes: replay.len(),
                stderr_bytes: 0,
                output_truncated,
                output_incomplete: input.output_incomplete,
                delivery: DeliveryState::default(),
                active_waiter: None,
                preempted_waiter: None,
                result: None,
                error_name: input.error_name.clone(),
                cancel: CancelToken::new(),
                force_cancel: CancelToken::new(),
                published_running: input.published_running,
                tombstone_sequence: 0,
                worker: None,
                callback: None,
                artifacts: None,
            }),
        });
        {
            let mut data = self.data.lock().expect("managed runtime lock poisoned");
            if data.shutting_down {
                data.pending_admissions = data.pending_admissions.saturating_sub(1);
                return Err(ManagedExecutionError::RuntimeStopping);
            }
            evict_oldest_tombstone(&mut data);
            data.pending_admissions = data.pending_admissions.saturating_sub(1);
            data.entries.insert(input.execution_id.clone(), Arc::clone(&entry));
        }
        if entry.lock().state.is_terminal() {
            self.finalize_replay(&entry).await;
        }
        self.prepare_snapshot_for_entry(&entry)
    }

    /// Reserves one future TTY admission.
    pub fn reserve_tty_capacity(&self) -> Result<(), ManagedExecutionError> {
        let mut data = self.data.lock().expect("managed runtime lock poisoned");
        if data.shutting_down {
            return Err(ManagedExecutionError::RuntimeStopping);
        }
        if contract::decide_admission(live_count(&data) + data.pending_admissions) == Admission::CapacityExhausted {
            return Err(ManagedExecutionError::ExecutionCapacityExceeded);
        }
        data.pending_admissions += 1;
        Ok(())
    }

    /// Returns one unused TTY capacity reservation.
    pub fn release_tty_capacity(&self) {
        let mut data = self.data.lock().expect("managed runtime lock poisoned");
        data.pending_admissions = data.pending_admissions.saturating_sub(1);
    }

    /// Updates and snapshots a TTY execution.
    pub async fn update_tty(&self, input: TtyUpdate) -> Result<PreparedSnapshot, ManagedExecutionError> {
        let entry = self.entry(&input.execution_id)?;
        self.apply_tty_update(&entry, &input).await?;
        self.prepare_snapshot_for_entry(&entry)
    }

    /// Updates only the lifecycle observation of a TTY execution.
    pub fn observe_tty_state(&self, execution_id: &str, state: SnapshotState) {
        let Ok(entry) = self.entry(execution_id) else {
            return;
        };
        let mut data = entry.lock();
        if matches!(data.backend_state, BackendState::Tty { .. }) {
            apply_snapshot_state(&mut data, state);
        }
    }

    /// Reports an execution's transport.
    pub fn backend_for(&self, execution_id: &str) -> Option<Backend> {
        self.entry(execution_id).ok().map(|entry| entry.lock().backend)
    }

    /// Reports the public lifecycle without claiming output.
    pub fn state_for(&self, execution_id: &str) -> Option<SnapshotState> {
        self.entry(execution_id)
            .ok()
            .map(|entry| snapshot_state(entry.lock().state))
    }

    /// Reports the latest TTY cursor.
    pub fn tty_cursor_for(&self, execution_id: &str) -> Option<TtyCursor> {
        let entry = self.entry(execution_id).ok()?;
        match entry.lock().backend_state {
            BackendState::Tty { cursor } => Some(cursor),
            BackendState::Captured | BackendState::Tombstone(_) => None,
        }
    }

    /// Applies a TTY observation without reserving its output.
    pub async fn refresh_tty(&self, input: TtyUpdate) -> Result<(), ManagedExecutionError> {
        let entry = self.entry(&input.execution_id)?;
        self.apply_tty_update(&entry, &input).await
    }

    /// Snapshots retained terminal facts only after live authority was discarded.
    pub fn retained_terminal_snapshot(
        &self,
        execution_id: &str,
    ) -> Result<Option<PreparedSnapshot>, ManagedExecutionError> {
        let entry = self.entry(execution_id)?;
        if !matches!(entry.lock().backend_state, BackendState::Tombstone(_)) {
            return Ok(None);
        }
        self.prepare_snapshot_for_entry(&entry).map(Some)
    }

    /// Whether this identity now names authority-free terminal facts.
    pub fn is_tombstone(&self, execution_id: &str) -> bool {
        self.entry(execution_id)
            .is_ok_and(|entry| matches!(entry.lock().backend_state, BackendState::Tombstone(_)))
    }

    /// Claims the right to wait outside this runtime without claiming output.
    pub fn reserve_external_wait(&self, execution_id: &str) -> Result<u64, ManagedExecutionError> {
        let entry = self.entry(execution_id)?;
        let waiter = self.next_reservation_id();
        let mut data = entry.lock();
        if data.active_waiter.is_some() || data.delivery.reservation.is_some() {
            return Err(ManagedExecutionError::ExecutionBusy);
        }
        data.active_waiter = Some(waiter);
        Ok(waiter)
    }

    /// Whether another effect displaced this external waiter.
    pub fn external_wait_preempted(&self, execution_id: &str, waiter_id: u64) -> bool {
        self.entry(execution_id)
            .map_or(true, |entry| entry.lock().preempted_waiter == Some(waiter_id))
    }

    /// Releases only wait ownership; the run remains live.
    pub fn release_external_wait(&self, execution_id: &str, waiter_id: u64) {
        if let Ok(entry) = self.entry(execution_id) {
            clear_active_waiter(&entry, waiter_id);
        }
    }

    /// Wakes the active waiter without ending the run.
    pub fn preempt_wait(&self, execution_id: &str) {
        if let Ok(entry) = self.entry(execution_id) {
            let mut data = entry.lock();
            data.preempted_waiter = data.active_waiter;
        }
    }

    /// Waits up to a bounded interval and then exclusively reserves output.
    pub async fn wait(
        &self,
        execution_id: &str,
        wait_ceiling_ms: u32,
        cancel_flag: Option<&AtomicBool>,
    ) -> Result<PreparedSnapshot, ManagedExecutionError> {
        if wait_ceiling_ms > contract::MAX_WAIT_CEILING_MS {
            return Err(ManagedExecutionError::InvalidWaitCeiling);
        }
        let entry = self.entry(execution_id)?;
        let waiter = self.next_reservation_id();
        {
            let mut data = entry.lock();
            if data.backend != Backend::Captured {
                return Err(ManagedExecutionError::TtyEffectRequired);
            }
            if data.active_waiter.is_some() || data.delivery.reservation.is_some() {
                return Err(ManagedExecutionError::ExecutionBusy);
            }
            data.active_waiter = Some(waiter);
        }
        let started = self.clock.elapsed();
        let result = loop {
            let (preempted, terminal) = {
                let data = entry.lock();
                (data.preempted_waiter == Some(waiter), data.state.is_terminal())
            };
            if preempted {
                break Err(ManagedExecutionError::WaitPreempted);
            }
            if terminal {
                break self.prepare_snapshot_for_entry(&entry);
            }
            if cancel_flag.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                let decision = contract::cancellation_decision(CancellationPoint::PublishedWait);
                debug_assert_eq!(decision, CancellationDecision::DetachWaiter);
                break Err(ManagedExecutionError::Cancelled);
            }
            if elapsed_since(self.clock.elapsed(), started) >= Duration::from_millis(u64::from(wait_ceiling_ms)) {
                break self.prepare_snapshot_for_entry(&entry);
            }
            self.drive_worker_tick(&entry).await;
        };
        clear_active_waiter(&entry, waiter);
        result
    }

    /// Requests cancellation and briefly waits for the completion barrier.
    pub async fn stop(&self, execution_id: &str, force: bool) -> Result<PreparedSnapshot, ManagedExecutionError> {
        let entry = self.entry(execution_id)?;
        {
            let mut data = entry.lock();
            if data.backend != Backend::Captured {
                return Err(ManagedExecutionError::TtyEffectRequired);
            }
            if !data.state.is_terminal() {
                apply_event(&mut data, Event::StopRequested);
                if force {
                    data.force_cancel.cancel();
                }
                data.cancel.cancel();
                data.preempted_waiter = data.active_waiter;
            }
        }
        let started = self.clock.elapsed();
        while !entry.lock().state.is_terminal() {
            if elapsed_since(self.clock.elapsed(), started) >= CAPTURED_STOP_SETTLE_TIMEOUT {
                let mut prepared = self.prepare_snapshot_for_entry(&entry)?;
                prepared.snapshot.state = SnapshotState::Lost;
                prepared.snapshot.output_incomplete = true;
                prepared.snapshot.error_name = Some("StopSettlementTimedOut".to_owned());
                return Ok(prepared);
            }
            self.drive_worker_tick(&entry).await;
        }
        self.prepare_snapshot_for_entry(&entry)
    }

    /// Lists live runs and TTY terminal runs whose authority has not been compacted.
    #[must_use]
    pub fn list(&self) -> Vec<ListItem> {
        let entries: Vec<_> = self
            .data
            .lock()
            .expect("managed runtime lock poisoned")
            .entries
            .values()
            .cloned()
            .collect();
        entries
            .into_iter()
            .filter_map(|entry| {
                let data = entry.lock();
                if data.state.is_terminal()
                    && (data.backend != Backend::Tty || matches!(data.backend_state, BackendState::Tombstone(_)))
                {
                    return None;
                }
                Some(ListItem {
                    execution_id: data.execution_id.clone(),
                    command: data.command.clone(),
                    state: snapshot_state(data.state),
                    backend: data.backend,
                    persistence: data.persistence,
                })
            })
            .collect()
    }

    /// Commits a named execution's reserved output suffix.
    pub fn commit_delivery(&self, execution_id: &str, reservation_id: u64) -> Result<(), ManagedExecutionError> {
        let entry = self.entry(execution_id)?;
        self.commit_entry_delivery(&entry, reservation_id)
    }

    /// Cancels delivery without advancing, so the same suffix can be replayed.
    pub fn cancel_delivery(&self, execution_id: &str, reservation_id: u64) -> Result<(), ManagedExecutionError> {
        let entry = self.entry(execution_id)?;
        Self::cancel_entry_delivery(&entry, reservation_id)
    }

    /// Commits a reservation without requiring its execution identity.
    pub fn commit_reservation(&self, reservation_id: u64) -> Result<(), ManagedExecutionError> {
        let entry = self.entry_for_reservation(reservation_id)?;
        self.commit_entry_delivery(&entry, reservation_id)
    }

    /// Cancels a reservation without requiring its execution identity.
    pub fn cancel_reservation(&self, reservation_id: u64) -> Result<(), ManagedExecutionError> {
        let entry = self.entry_for_reservation(reservation_id)?;
        Self::cancel_entry_delivery(&entry, reservation_id)
    }

    /// Releases a reservation and puts the output it was shown back, so the
    /// next delivery replays it along with whatever arrived since.
    fn cancel_entry_delivery(entry: &Entry, reservation_id: u64) -> Result<(), ManagedExecutionError> {
        let mut data = entry.lock();
        data.delivery = data
            .delivery
            .cancel(reservation_id)
            .map_err(|_| ManagedExecutionError::UnknownReservation)?;
        data.output.withdraw();
        Ok(())
    }

    /// Stops accepting work, cancels every live run, then awaits every worker.
    pub async fn shutdown(&self) {
        let entries = {
            let mut data = self.data.lock().expect("managed runtime lock poisoned");
            if data.shutting_down {
                return;
            }
            data.shutting_down = true;
            data.entries.values().cloned().collect::<Vec<_>>()
        };
        for entry in &entries {
            let data = entry.lock();
            if !data.state.is_terminal() {
                data.cancel.cancel();
            }
        }
        for entry in entries {
            if entry.lock().backend == Backend::Captured {
                self.drive_worker_to_completion(&entry).await;
            }
        }
    }

    fn entry(&self, execution_id: &str) -> Result<Arc<Entry>, ManagedExecutionError> {
        self.data
            .lock()
            .expect("managed runtime lock poisoned")
            .entries
            .get(execution_id)
            .cloned()
            .ok_or(ManagedExecutionError::ExecutionNotFound)
    }

    fn next_reservation_id(&self) -> u64 {
        let mut data = self.data.lock().expect("managed runtime lock poisoned");
        let value = data.next_reservation_id;
        data.next_reservation_id = data.next_reservation_id.wrapping_add(1).max(1);
        value
    }

    fn entry_for_reservation(&self, reservation_id: u64) -> Result<Arc<Entry>, ManagedExecutionError> {
        self.data
            .lock()
            .expect("managed runtime lock poisoned")
            .entries
            .values()
            .find(|entry| {
                entry
                    .lock()
                    .delivery
                    .reservation
                    .is_some_and(|reservation| reservation.waiter_id == reservation_id)
            })
            .cloned()
            .ok_or(ManagedExecutionError::UnknownReservation)
    }

    fn prepare_snapshot_for_entry(&self, entry: &Arc<Entry>) -> Result<PreparedSnapshot, ManagedExecutionError> {
        let reservation_id = self.next_reservation_id();
        let mut data = entry.lock();
        let output_delta = data.output.pending().to_vec();
        let observed_end = data.delivery.committed.saturating_add(output_delta.len() as u64);
        data.delivery = data
            .delivery
            .prepare(reservation_id, observed_end)
            .map_err(|error| match error {
                contract::PrepareDeliveryError::ExecutionBusy => ManagedExecutionError::ExecutionBusy,
                contract::PrepareDeliveryError::InvalidOutputRange => ManagedExecutionError::InvalidOutputRange,
            })?;
        let result = data.result.as_ref().and_then(|value| value.command_result.as_ref());
        let state = match &data.backend_state {
            BackendState::Tombstone(tombstone) => snapshot_state_from_tombstone(*tombstone),
            BackendState::Captured | BackendState::Tty { .. } => snapshot_state(data.state),
        };
        Ok(PreparedSnapshot {
            reservation_id,
            snapshot: Snapshot {
                execution_id: data.execution_id.clone(),
                command: data.command.clone(),
                cwd: data.cwd.clone(),
                retained: data.published_running || !data.state.is_terminal(),
                state,
                backend: data.backend,
                persistence: data.persistence,
                output_delta,
                output_truncated: data.output_truncated || result.is_some_and(|value| value.truncated),
                output_incomplete: data.output_incomplete || result.is_some_and(|value| value.output_incomplete),
                duration_ms: result.and_then(|value| value.duration_ms),
                output_file: data.output_handle.clone(),
                output_framed_bytes: data.output_framed_bytes,
                stdout_bytes: result.map_or(data.stdout_bytes, |value| value.stdout_bytes),
                stderr_bytes: result.map_or(data.stderr_bytes, |value| value.stderr_bytes),
                error_name: data.error_name.clone(),
            },
        })
    }

    async fn apply_tty_update(&self, entry: &Arc<Entry>, input: &TtyUpdate) -> Result<(), ManagedExecutionError> {
        let replay = input.replay_output.as_deref().unwrap_or(&input.output).to_vec();
        let (capture, terminal) = {
            let mut data = entry.lock();
            let BackendState::Tty { cursor } = &mut data.backend_state else {
                return Err(ManagedExecutionError::InvalidBackend);
            };
            if let Some(next) = input.next_cursor {
                next.validate()?;
                if next.segment < cursor.segment || (next.segment == cursor.segment && next.offset < cursor.offset) {
                    return Err(ManagedExecutionError::InvalidTtyCursor);
                }
                *cursor = next;
            }
            if !data.state.is_terminal() {
                apply_snapshot_state(&mut data, input.state);
            }
            data.published_running |= input.published_running;
            data.stdout_bytes = data.stdout_bytes.saturating_add(replay.len());
            data.output_truncated |= data.output.append(&input.output);
            data.output_truncated |= input.output_incomplete;
            data.output_incomplete |= input.output_incomplete;
            if let Some(error) = &input.error_name {
                data.error_name = Some(error.clone());
            }
            (data.capture.take(), data.state.is_terminal())
        };
        let mut capture = capture;
        if let Some(value) = capture.as_mut() {
            value.append_accepted(Stream::Stdout, &replay).await;
        }
        if capture.is_some() {
            entry.lock().capture = capture;
        }
        if terminal {
            self.finalize_replay(entry).await;
        }
        Ok(())
    }

    fn commit_entry_delivery(&self, entry: &Arc<Entry>, reservation_id: u64) -> Result<(), ManagedExecutionError> {
        let tombstone_sequence = {
            let mut runtime = self.data.lock().expect("managed runtime lock poisoned");
            let sequence = runtime.next_tombstone_sequence;
            runtime.next_tombstone_sequence = runtime.next_tombstone_sequence.wrapping_add(1).max(1);
            sequence
        };
        let mut data = entry.lock();
        let reservation = data
            .delivery
            .reservation
            .ok_or(ManagedExecutionError::UnknownReservation)?;
        let next = data
            .delivery
            .commit(reservation_id)
            .map_err(|_| ManagedExecutionError::UnknownReservation)?;
        let delivered = usize::try_from(reservation.range.end - reservation.range.start)
            .map_err(|_| ManagedExecutionError::InvalidOutputRange)?;
        if delivered > data.output.shown() {
            return Err(ManagedExecutionError::InvalidOutputRange);
        }
        data.output.delivered(delivered);
        data.delivery = next;
        data.output_truncated = data.output.is_clipped();
        let terminal = data.state.is_terminal();
        let remove = terminal && !data.published_running;
        if terminal && data.published_running {
            Self::clear_authority(&mut data, tombstone_sequence);
        }
        let identity = data.execution_id.clone();
        drop(data);
        if remove {
            self.data
                .lock()
                .expect("managed runtime lock poisoned")
                .entries
                .remove(&identity);
        }
        Ok(())
    }

    async fn drive_worker_tick(&self, entry: &Arc<Entry>) {
        let worker = entry.lock().worker.take();
        let Some(worker) = worker else {
            self.timer.sleep(POLL_INTERVAL).await;
            return;
        };
        match select(worker, self.timer.sleep(POLL_INTERVAL)).await {
            Either::Left((result, _)) => self.finish_worker(entry, result).await,
            Either::Right(((), worker)) => entry.lock().worker = Some(worker),
        }
    }

    async fn drive_worker_to_completion(&self, entry: &Arc<Entry>) {
        while !entry.lock().state.is_terminal() {
            self.drive_worker_tick(entry).await;
        }
    }

    async fn finish_worker(
        &self,
        entry: &Arc<Entry>,
        routed: Result<crate::command_route::RoutedCommandResult, RoutedRunError>,
    ) {
        let unpublished_cancel = {
            let data = entry.lock();
            !data.published_running && data.cancel.is_cancelled() && !matches!(data.state, State::Stopping)
        };
        if unpublished_cancel {
            let mut capture = entry.lock().capture.take();
            if let Some(capture) = capture.as_mut() {
                capture.discard().await;
            }
        } else {
            self.finalize_replay(entry).await;
        }
        let mut data = entry.lock();
        match routed {
            Ok(routed) => {
                let status = status_from_result(&routed.result);
                data.result = Some(routed.result);
                apply_event(&mut data, Event::ProcessTerminated(status));
                apply_event(&mut data, Event::OutputDrained);
            }
            Err(error) => {
                let state = state_for_worker_error(&error, data.state);
                data.error_name = if error.is_timeout() {
                    Some("TimeoutExpired".to_owned())
                } else if matches!(state, State::Stopped(_)) {
                    None
                } else {
                    Some(error.to_string())
                };
                data.barrier = data.barrier.observe(Event::OutputDrained);
                data.state = state;
            }
        }
    }

    async fn finalize_replay(&self, entry: &Arc<Entry>) {
        let mut capture = {
            let mut data = entry.lock();
            if data.output_handle.is_some() {
                return;
            }
            data.capture.take()
        };
        let Some(capture_ref) = capture.as_mut() else {
            return;
        };
        let replay = capture_ref.retain().await;
        let descriptor = match replay {
            Some(trogonai_harness_types::CommandOutputReplay::Available(descriptor)) => Some(descriptor),
            Some(trogonai_harness_types::CommandOutputReplay::Unavailable) | None => None,
        };
        capture_ref.release_retained().await;
        let mut data = entry.lock();
        if let Some(descriptor) = descriptor {
            data.output_handle = Some(descriptor.handle);
            data.output_framed_bytes = descriptor.framed_bytes;
        }
        data.capture = capture;
    }

    fn clear_authority(data: &mut EntryData, tombstone_sequence: u64) {
        if matches!(data.backend_state, BackendState::Tombstone(_)) {
            return;
        }
        let Ok(tombstone) = data.state.to_tombstone(data.delivery) else {
            return;
        };
        data.capture = None;
        data.worker = None;
        data.backend_state = BackendState::Tombstone(tombstone);
        data.tombstone_sequence = tombstone_sequence;
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let mut data = self.data.lock().expect("managed runtime lock poisoned");
        for entry in data.entries.values() {
            let mut entry = entry.lock();
            entry.cancel.cancel();
            entry.worker = None;
        }
        data.entries.clear();
    }
}

fn captured_worker(worker: CapturedWorker) -> WorkerFuture {
    Box::pin(async move {
        let (cancel, force) = {
            let data = worker.entry.lock();
            (data.cancel.clone(), data.force_cancel.clone())
        };
        let deadline = worker.timeout_ms.map_or_else(RunDeadline::none, |milliseconds| {
            RunDeadline::new(now_ms(worker.clock.as_ref()), milliseconds)
        });
        let mut settings = RouteSettings::of(worker.target_os)
            .keeping_at_most(worker.max_output_bytes)
            .within(deadline)
            .stopped_by(cancel)
            .killed_by(force)
            .showing(CallbackProjection::Raw);
        if let Some(artifacts) = worker.artifacts.as_deref() {
            settings = settings.spilling_to(artifacts);
        }
        let machine = Machine {
            spawn: worker.spawn.as_ref(),
            clock: worker.clock.as_ref(),
            snapshots: crate::shell_snapshot::installed(),
        };
        let tracer = Tracer::disabled();
        let mut watcher = EntryWatcher { entry: worker.entry };
        execute_prepared_command(&worker.route, &settings, &machine, &tracer, &mut watcher).await
    })
}

struct EntryWatcher {
    entry: Arc<Entry>,
}

#[async_trait]
impl RunWatcher for EntryWatcher {
    async fn saw(&mut self, delivery: Delivery) {
        let Some(chunk) = delivery.accepted else {
            return;
        };
        let (mut capture, callback) = {
            let mut data = self.entry.lock();
            match chunk.stream {
                Stream::Stdout => data.stdout_bytes = data.stdout_bytes.saturating_add(chunk.bytes.len()),
                Stream::Stderr => data.stderr_bytes = data.stderr_bytes.saturating_add(chunk.bytes.len()),
            }
            data.output_truncated |= data.output.append(&chunk.bytes);
            (data.capture.take(), data.callback.clone())
        };
        if let Some(capture) = capture.as_mut() {
            capture.append_accepted(chunk.stream, &chunk.bytes).await;
        }
        if capture.is_some() {
            self.entry.lock().capture = capture;
        }
        if let Some(callback) = callback {
            let _ = callback(chunk.stream, &chunk.bytes);
        }
    }
}

fn authority_context(authority: &CommandExecutionAuthority) -> &CommandContext {
    match authority {
        CommandExecutionAuthority::DirectOnly(fingerprint) => fingerprint.context(),
        CommandExecutionAuthority::ShellAllowed { fingerprint, .. } => fingerprint.context(),
    }
}

fn matches_captured_input(data: &EntryData, input: &StartCapturedInput) -> bool {
    data.backend == Backend::Captured
        && data.command == input.command
        && data.cwd == input.cwd
        && data.environment == input.environment
        && data.max_output_bytes == input.max_output_bytes
        && data.timeout_ms == input.timeout_ms
        && same_artifacts(data.artifacts.as_ref(), input.artifacts.as_ref())
}

/// Whether two runs would spill their output to the same place.
///
/// Here the destination is the sink itself, so identity is the sink's: two sinks are the same
/// one or they are not. This is stricter than comparing paths, and deliberately so, since a
/// caller that reopens the same directory behind a new sink is refused as a conflict rather
/// than silently handed the first run's spill.
fn same_artifacts(left: Option<&Arc<dyn CommandArtifacts>>, right: Option<&Arc<dyn CommandArtifacts>>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        _ => false,
    }
}

fn live_count(data: &RuntimeData) -> usize {
    data.entries
        .values()
        .filter(|entry| !matches!(entry.lock().backend_state, BackendState::Tombstone(_)))
        .count()
}

fn evict_oldest_tombstone(data: &mut RuntimeData) {
    let mut tombstone_count = 0;
    let mut eviction_candidates = Vec::new();
    for (identity, entry) in &data.entries {
        let entry_data = entry.lock();
        if !matches!(entry_data.backend_state, BackendState::Tombstone(_)) {
            continue;
        }
        tombstone_count += 1;
        if entry_data.delivery.reservation.is_none() {
            eviction_candidates.push((identity.clone(), entry_data.tombstone_sequence));
        }
    }
    if tombstone_count < contract::MAX_TOMBSTONES {
        return;
    }
    eviction_candidates.sort_by_key(|(_, sequence)| *sequence);
    if let Some((identity, _)) = eviction_candidates.first() {
        data.entries.remove(identity);
    }
}

fn apply_event(data: &mut EntryData, event: Event) {
    let transition = contract::transition(data.state, data.barrier, event);
    data.state = transition.state;
    data.barrier = transition.barrier;
}

fn apply_snapshot_state(data: &mut EntryData, state: SnapshotState) {
    match state {
        SnapshotState::Running => {}
        SnapshotState::Completed(status) => {
            apply_event(data, Event::ProcessTerminated(status));
            apply_event(data, Event::OutputDrained);
        }
        SnapshotState::Stopped(status) => {
            apply_event(data, Event::StopRequested);
            if let Some(status) = status {
                apply_event(data, Event::ProcessTerminated(status));
                apply_event(data, Event::OutputDrained);
            } else {
                data.state = State::Stopped(None);
                data.barrier = CompletionBarrier {
                    status: None,
                    output_drained: true,
                };
            }
        }
        SnapshotState::Lost => apply_event(data, Event::BackendLost),
    }
}

fn state_from_snapshot(state: SnapshotState) -> State {
    match state {
        SnapshotState::Running => State::Running,
        SnapshotState::Completed(status) => State::Completed(status),
        SnapshotState::Stopped(status) => State::Stopped(status),
        SnapshotState::Lost => State::Lost,
    }
}

fn barrier_for_state(state: State) -> CompletionBarrier {
    match state {
        State::Completed(status) | State::Stopped(Some(status)) => CompletionBarrier {
            status: Some(status),
            output_drained: true,
        },
        State::Stopped(None) | State::Lost => CompletionBarrier {
            status: None,
            output_drained: true,
        },
        State::Starting | State::Running | State::Stopping => CompletionBarrier::default(),
    }
}

fn snapshot_state(state: State) -> SnapshotState {
    match state {
        State::Starting | State::Running | State::Stopping => SnapshotState::Running,
        State::Completed(status) => SnapshotState::Completed(status),
        State::Stopped(status) => SnapshotState::Stopped(status),
        State::Lost => SnapshotState::Lost,
    }
}

fn snapshot_state_from_tombstone(tombstone: Tombstone) -> SnapshotState {
    match tombstone.terminal_state {
        TerminalState::Completed => {
            SnapshotState::Completed(tombstone.status.expect("a completed tombstone retains its status"))
        }
        TerminalState::Stopped => SnapshotState::Stopped(tombstone.status),
        TerminalState::Lost => SnapshotState::Lost,
    }
}

fn status_from_result(result: &RunCommandResult) -> CommandStatus {
    let Some(command) = &result.command_result else {
        return CommandStatus::Indeterminate;
    };
    if command.termination_indeterminate {
        CommandStatus::Indeterminate
    } else if let Some(code) = command.exit_code {
        CommandStatus::ExitCode(code)
    } else if let Some(signal) = command.signal {
        CommandStatus::Signal(signal)
    } else {
        CommandStatus::Finished
    }
}

fn state_for_worker_error(error: &RoutedRunError, previous: State) -> State {
    let requested_stop = matches!(previous, State::Stopping)
        && matches!(
            error,
            RoutedRunError::Direct(crate::direct_execution::DirectRunError::Cancelled)
                | RoutedRunError::Command(crate::command_execution::CommandRunError::Run(
                    crate::shell_execution::ShellRunError::Cancelled
                ))
        );
    if error.is_timeout() || requested_stop {
        State::Stopped(None)
    } else {
        State::Lost
    }
}

fn clear_active_waiter(entry: &Entry, waiter_id: u64) {
    let mut data = entry.lock();
    if data.active_waiter == Some(waiter_id) {
        data.active_waiter = None;
    }
    if data.preempted_waiter == Some(waiter_id) {
        data.preempted_waiter = None;
    }
}

fn elapsed_since(now: Duration, started: Duration) -> Duration {
    now.checked_sub(started).unwrap_or_default()
}

#[cfg(test)]
mod tests;
