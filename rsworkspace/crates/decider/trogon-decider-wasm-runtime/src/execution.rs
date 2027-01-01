//! Command execution against a compiled WASM decider module.
//!
//! [`trogon_decider_runtime::DeciderRuntime`] coordinates admission, authorization,
//! conditional append and retries. [`Wasm`] creates a fresh guest session per attempt,
//! folds history into it and prepares a batch of encoded events.
//!
//! # Snapshot and decide ordering
//!
//! A successful guest decision includes application of its events. The session
//! holds that provisional state until the host takes a snapshot or drops it.
//! The host persists a snapshot only after the guarded append succeeds.
//!
//! # Guest calls run off the async executor
//!
//! Every guest export call is fuel-metered and wall-clock bounded (see
//! [`crate::WasmDeciderEngine::arm_guest_call`]), but a synchronous guest call
//! still occupies whatever thread calls it for up to that budget. Running it
//! inline on the async executor would stall every other task that executor
//! thread is responsible for. Both [`WithoutSnapshots`] and
//! [`WithSnapshotStore`] executions instead move each contiguous run of guest
//! calls onto a blocking thread pool via [`spawn_guest`], resuming the async
//! task only for real I/O (`StreamRead`, `StreamAppend`, `SnapshotRead`).

use std::borrow::Borrow;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use trogon_decider_runtime::execution::runtime::{Attempt, ExecutionAdapter, Prepared};

use opentelemetry::metrics::{Counter, Histogram};
use opentelemetry::{KeyValue, global};
use thiserror::Error;
use trogon_decider_runtime::{
    AdmissionError, CommandId, DiscardAndReplaySnapshotFailure, Event, EventId, FailOnSnapshotFailure, Headers,
    OverloadedError, PreconditionConflictError, ReadAfterOverflowError, ReadFrom, ReadSnapshotRequest,
    ReadStreamRequest, ReplayBounds, ReplayCursor, ReplayLimitExceededError, Snapshot, SnapshotAheadOfStreamError,
    SnapshotCadence, SnapshotFailure, SnapshotFailureDecision, SnapshotRead, SnapshotTaskScheduler, SnapshotWrite,
    StreamAppend, StreamEvent, StreamPosition, StreamRead, StreamWritePrecondition, UnauthorizedError,
    WithoutSnapshots, WritePrecondition, WriteSnapshotRequest, ensure_replay_within_limit, read_stream_for_execution,
};
use trogon_decider_wit::host::{self, AnyEnvelope, CommandEnvelope, DecideError};
use trogon_semconv::{attribute, metric, span};
use trogon_std::NowV7;
use wasmtime::Store;

use crate::constants::METER_NAME;
use crate::{
    EvolveError, GuestCommandDiagnostic, OpaqueSnapshotPayload, SnapshotRestoreError, WasmCommandSpec,
    WasmDeciderEngine, WasmDeciderModule, WasmSnapshotId,
};

struct WasmExecutionMetrics {
    execution_duration: Histogram<f64>,
    fuel_consumed: Histogram<u64>,
    traps: Counter<u64>,
}

impl WasmExecutionMetrics {
    fn new() -> Self {
        let meter = global::meter(METER_NAME);
        Self {
            execution_duration: metric::build_decider_wasm_execution_duration(&meter),
            fuel_consumed: metric::build_decider_wasm_fuel_consumed(&meter),
            traps: metric::build_decider_wasm_traps(&meter),
        }
    }
}

static METRICS: OnceLock<WasmExecutionMetrics> = OnceLock::new();

fn metrics() -> &'static WasmExecutionMetrics {
    METRICS.get_or_init(WasmExecutionMetrics::new)
}

/// Module, version, and command type shared by every guest phase span and
/// metric recorded for one command execution.
#[derive(Debug, Clone)]
struct GuestPhaseContext {
    module_name: String,
    module_version: String,
    command_type: String,
}

impl GuestPhaseContext {
    fn new(module: &WasmDeciderModule, command: &CommandEnvelope) -> Self {
        Self {
            module_name: module.name().to_string(),
            module_version: module.version().to_string(),
            command_type: command.type_.clone(),
        }
    }
}

fn phase_attributes(context: &GuestPhaseContext, phase: attribute::GuestPhase) -> [KeyValue; 4] {
    [
        KeyValue::new(attribute::MODULE_NAME, context.module_name.clone()),
        KeyValue::new(attribute::MODULE_VERSION, context.module_version.clone()),
        KeyValue::new(attribute::COMMAND_TYPE, context.command_type.clone()),
        KeyValue::new(attribute::GUEST_PHASE, phase.as_str()),
    ]
}

fn record_phase_metrics(
    context: &GuestPhaseContext,
    phase: attribute::GuestPhase,
    duration: Duration,
    fuel_consumed: u64,
) {
    let attributes = phase_attributes(context, phase);
    metrics().execution_duration.record(duration.as_secs_f64(), &attributes);
    metrics().fuel_consumed.record(fuel_consumed, &attributes);
}

fn record_phase_trap(
    context: &GuestPhaseContext,
    phase: attribute::GuestPhase,
    classification: attribute::TrapClassification,
) {
    let mut attributes = phase_attributes(context, phase).to_vec();
    attributes.push(KeyValue::new(attribute::TRAP_CLASSIFICATION, classification.as_str()));
    metrics().traps.add(1, &attributes);
}

fn phase_fuel_consumed<T>(store: &Store<T>, fuel_budget: u64) -> u64 {
    store
        .get_fuel()
        .map_or(fuel_budget, |remaining| fuel_budget.saturating_sub(remaining))
}

fn trap_classification(error: &wasmtime::Error) -> attribute::TrapClassification {
    if is_epoch_deadline_exceeded(error) {
        attribute::TrapClassification::DeadlineExceeded
    } else {
        attribute::TrapClassification::Trap
    }
}

/// The appended events and stream position returned by [`trogon_decider_runtime::DeciderRuntime::execute`] on success.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct WasmCommandSuccess {
    /// The stream position after the append.
    pub stream_position: StreamPosition,
    /// The appended events, including the IDs minted by the host.
    pub events: Vec<Event>,
}

/// Error taxonomy for a WASM command execution attempt.
#[derive(Debug, Error)]
pub enum WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError> {
    /// The guest rejected the command as a domain failure.
    #[error("command rejected: {0}")]
    Rejected(GuestCommandDiagnostic),
    /// The guest faulted while deciding the command.
    #[error("command faulted: {0}")]
    Faulted(GuestCommandDiagnostic),
    /// The guest's `decide` call reported success but returned zero events,
    /// violating the WIT `decide` contract's non-empty invariant (see
    /// `world.wit`). Rejected before the session is folded, snapshotted, or
    /// appended, the same as [`Self::Rejected`] and [`Self::Faulted`].
    #[error("command decided no events")]
    EmptyDecision,
    /// The guest could not apply a recorded event during replay.
    #[error("command state evolution failed: {}", .0.diagnostic().message)]
    Evolve(#[source] EvolveError),
    /// The guest could not compute the command's stream id.
    #[error("command stream id resolution failed: {0}")]
    StreamId(GuestCommandDiagnostic),
    /// A guest call trapped (fuel exhaustion, memory limit, or ABI failure).
    ///
    /// Wasmtime reports a trap at the host boundary. A guest can return a
    /// structured error through [`Self::Faulted`]. Epoch interruptions use
    /// [`Self::DeadlineExceeded`].
    #[error("guest call trapped")]
    Trap(#[source] wasmtime::Error),
    /// A guest call exceeded its wall-clock epoch deadline.
    ///
    /// Wasmtime's epoch-based interruption raised this instead of the guest
    /// exhausting its fuel budget first, meaning the guest was still running
    /// but too slowly. Distinguished from [`Self::Trap`] so callers can tell
    /// a hung guest apart from every other host-level trap.
    #[error("guest call exceeded its wall-clock deadline")]
    DeadlineExceeded(#[source] wasmtime::Error),
    /// The module could not be instantiated for this command.
    #[error("failed to instantiate wasm component")]
    Instantiate(#[source] wasmtime::Error),
    /// Snapshot loading failed before replaying stream history.
    #[error("command snapshot read failed: {0}")]
    ReadSnapshot(#[source] ReadSnapshotError),
    /// The guest could not decode or restore the supplied snapshot.
    #[error("invalid command snapshot: {}", .0.diagnostic().message)]
    InvalidSnapshot(#[source] SnapshotRestoreError),
    /// Stream history loading failed.
    #[error("command stream read failed: {0}")]
    ReadStream(#[source] ReadStreamError),
    /// Appending the decided events failed after the command was accepted.
    #[error("command stream append failed: {0}")]
    Append(#[source] AppendStreamError),
    /// The loaded snapshot claims a position newer than the stream can prove.
    #[error("{0}")]
    SnapshotAheadOfStream(SnapshotAheadOfStreamError),
    /// The snapshot's recorded position cannot be advanced (u64 overflow).
    #[error("{0}")]
    ReadAfterOverflow(#[source] ReadAfterOverflowError),
    /// The stream read for this command returned more events than the
    /// configured [`ReplayLimit`](trogon_decider_runtime::ReplayLimit) allows to replay into the guest session.
    #[error("{0}")]
    ReplayLimitExceeded(ReplayLimitExceededError),
    /// The caller's expected revision cannot be reconciled with the write
    /// precondition the module declares for this command.
    #[error("{0}")]
    PreconditionConflict(#[source] PreconditionConflictError),
    /// The blocking task running guest calls panicked or was cancelled.
    #[error("guest execution task failed")]
    Blocking(#[source] tokio::task::JoinError),
    /// The configured [`CommandAdmission`](trogon_decider_runtime::CommandAdmission) limiter had no capacity, so the
    /// command was shed before any guest store was created.
    #[error("{0}")]
    Overloaded(OverloadedError),
    /// The configured [`CommandAuthorizer`](trogon_decider_runtime::CommandAuthorizer) refused this principal, or none was
    /// supplied, so the command was denied before any guest store was created.
    #[error("{0}")]
    Unauthorized(#[source] UnauthorizedError),
}

/// Module identity, command type, and stream id a [`WasmSnapshotFailurePolicy`]
/// inspects before deciding how to react to a snapshot a [`Wasm`]
/// cannot trust.
///
/// Mirrors [`trogon_decider_runtime::SnapshotFailureContext`], adapted for the
/// WASM boundary: there is no typed `Decider` to hand the policy, so this
/// carries the identity the wasm execution actually has in hand at this point
/// instead of a command reference.
#[derive(Debug)]
pub struct WasmSnapshotFailureContext<'a, ReadSnapshotError> {
    /// Name of the module executing the command that triggered this failure.
    pub module_name: &'a str,
    /// Version of the module executing the command that triggered this failure.
    pub module_version: &'a str,
    /// Wire type URL of the command that triggered this failure.
    pub command_type: &'a str,
    /// Stream id the command resolved before loading its snapshot.
    pub stream_id: &'a str,
    /// The failure the policy must decide how to handle.
    pub failure: SnapshotFailure<'a, ReadSnapshotError, SnapshotRestoreError>,
}

/// Chooses how a [`Wasm`] reacts to a snapshot it cannot trust.
///
/// Mirrors [`trogon_decider_runtime::SnapshotFailurePolicy`] for the WASM
/// boundary, which has no typed `Decider` to bound the policy on.
/// [`FailOnSnapshotFailure`] keeps today's behavior of failing the command;
/// [`DiscardAndReplaySnapshotFailure`] discards the bad snapshot and replays
/// from the beginning of the stream. Both are reused directly from
/// `trogon_decider_runtime` since neither carries decider-specific state.
pub trait WasmSnapshotFailurePolicy<ReadSnapshotError> {
    /// Decides how the command execution should react to the given snapshot failure.
    fn decide_snapshot_failure(
        &self,
        context: WasmSnapshotFailureContext<'_, ReadSnapshotError>,
    ) -> SnapshotFailureDecision;
}

impl<ReadSnapshotError> WasmSnapshotFailurePolicy<ReadSnapshotError> for FailOnSnapshotFailure {
    fn decide_snapshot_failure(
        &self,
        _context: WasmSnapshotFailureContext<'_, ReadSnapshotError>,
    ) -> SnapshotFailureDecision {
        SnapshotFailureDecision::Fail
    }
}

impl<ReadSnapshotError> WasmSnapshotFailurePolicy<ReadSnapshotError> for DiscardAndReplaySnapshotFailure {
    fn decide_snapshot_failure(
        &self,
        _context: WasmSnapshotFailureContext<'_, ReadSnapshotError>,
    ) -> SnapshotFailureDecision {
        SnapshotFailureDecision::DiscardAndReplay
    }
}

/// Adapter for a loaded module. The module may be owned, borrowed, or shared in an Arc.
#[derive(Clone)]
pub struct Wasm<M> {
    module: M,
}

impl<M: Borrow<WasmDeciderModule>> Wasm<M> {
    /// Uses the module's descriptor for command routing and write conditions.
    pub fn new(module: M) -> Self {
        Self { module }
    }
}

/// The host's snapshot store, write cadence, task scheduler and failure policy.
pub struct WithSnapshotStore<'a, S, Sched, F = FailOnSnapshotFailure> {
    store: &'a S,
    task_scheduler: &'a Sched,
    cadence: SnapshotCadence,
    failure_policy: F,
}

impl<'a, S, Sched> WithSnapshotStore<'a, S, Sched> {
    /// Attaches a store and scheduler. A cadence of [`SnapshotCadence::Never`]
    /// permits reads and skips all writes, including repairs.
    pub fn new(store: &'a S, task_scheduler: &'a Sched, cadence: SnapshotCadence) -> Self {
        Self {
            store,
            task_scheduler,
            cadence,
            failure_policy: FailOnSnapshotFailure,
        }
    }
}

impl<'a, S, Sched, F> WithSnapshotStore<'a, S, Sched, F> {
    /// Selects recovery for unreadable or invalid snapshots.
    pub fn with_snapshot_failure_policy<Next>(self, failure_policy: Next) -> WithSnapshotStore<'a, S, Sched, Next> {
        WithSnapshotStore {
            store: self.store,
            task_scheduler: self.task_scheduler,
            cadence: self.cadence,
            failure_policy,
        }
    }
}

/// The first chunk of prior stream events to replay, the stream's current
/// position, and the raw snapshot bytes passed to the guest session
/// constructor.
///
/// The events stay [`StreamEvent`]s rather than guest envelopes because a
/// chunked replay walks from the position of the last event it folded, which
/// an envelope no longer carries.
pub struct ReplayContext {
    stream_events: Vec<StreamEvent>,
    current_position: Option<StreamPosition>,
    snapshot_bytes: Option<Vec<u8>>,
    discarded_snapshot: bool,
}

impl ReplayContext {
    async fn from_beginning<E: StreamRead<str>>(
        event_store: &E,
        stream_id: &str,
        bounds: ReplayBounds,
    ) -> Result<Self, E::Error> {
        let read = read_stream_for_execution(
            event_store,
            ReadStreamRequest {
                stream_id,
                from: ReadFrom::Beginning,
            },
            bounds.read_bound(0),
        )
        .await?;
        Ok(Self {
            stream_events: read.events,
            current_position: read.current_position,
            snapshot_bytes: None,
            discarded_snapshot: false,
        })
    }
}

mod sealed;

/// Why a sandboxed command execution could not assemble the session state and history to replay.
///
/// Widened into the matching [`WasmCommandError`] variants by the skeleton that called it.
#[derive(Debug, Error)]
pub enum WasmLoadReplayError<ReadSnapshotError, ReadStreamError> {
    /// The snapshot store could not be read, and the failure policy chose to fail.
    #[error("{0}")]
    ReadSnapshot(#[source] ReadSnapshotError),
    /// The stream could not be read.
    #[error("{0}")]
    ReadStream(#[source] ReadStreamError),
    /// A snapshot claimed a position the stream cannot prove, and the failure policy chose to fail.
    #[error("{0}")]
    SnapshotAheadOfStream(SnapshotAheadOfStreamError),
    /// A snapshot's position cannot be advanced to the first event after it.
    #[error("{0}")]
    ReadAfterOverflow(#[source] ReadAfterOverflowError),
}

impl<ReadSnapshotError, ReadStreamError, AppendStreamError>
    From<WasmLoadReplayError<ReadSnapshotError, ReadStreamError>>
    for WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>
{
    fn from(error: WasmLoadReplayError<ReadSnapshotError, ReadStreamError>) -> Self {
        match error {
            WasmLoadReplayError::ReadSnapshot(error) => Self::ReadSnapshot(error),
            WasmLoadReplayError::ReadStream(error) => Self::ReadStream(error),
            WasmLoadReplayError::SnapshotAheadOfStream(ahead) => Self::SnapshotAheadOfStream(ahead),
            WasmLoadReplayError::ReadAfterOverflow(error) => Self::ReadAfterOverflow(error),
        }
    }
}

/// The result of loading snapshot bytes and the first chunk of history.
pub type WasmLoadReplayResult<ReadSnapshotError, ReadStreamError> =
    Result<ReplayContext, WasmLoadReplayError<ReadSnapshotError, ReadStreamError>>;

/// Loads and stores guest snapshot bytes for the [`Wasm`] adapter.
/// The guest decides whether it can restore the bytes. The host chooses
/// whether to fail or replay the stream when restoration fails.
pub trait WasmExecutionSnapshots: sealed::Sealed {
    /// How a snapshot read can fail. [`Infallible`](std::convert::Infallible) when there is no
    /// store to read from.
    type ReadError;

    /// Loads the snapshot to resume the guest session from and the stream events recorded after it.
    fn load_replay_context<E>(
        &self,
        module: &WasmDeciderModule,
        command: &CommandEnvelope,
        event_store: &E,
        stream_id: &str,
        bounds: ReplayBounds,
    ) -> impl Future<Output = WasmLoadReplayResult<Self::ReadError, <E as StreamRead<str>>::Error>> + Send
    where
        E: StreamRead<str>;

    /// Decides whether to start a full replay after the guest refused a snapshot.
    fn on_invalid_snapshot(
        &self,
        _module: &WasmDeciderModule,
        _command: &CommandEnvelope,
        _stream_id: &str,
        _error: &SnapshotRestoreError,
    ) -> SnapshotFailureDecision {
        SnapshotFailureDecision::Fail
    }

    /// The host's write cadence, or [`SnapshotCadence::Never`] without a store.
    fn snapshot_cadence(&self) -> SnapshotCadence;

    /// Persists the bytes the guest serialized itself into, if there is a store to persist them to.
    fn store(&self, module: &WasmDeciderModule, stream_id: &str, stream_position: StreamPosition, bytes: Vec<u8>);
}

impl sealed::Sealed for WithoutSnapshots {}

impl WasmExecutionSnapshots for WithoutSnapshots {
    type ReadError = std::convert::Infallible;

    async fn load_replay_context<E>(
        &self,
        _module: &WasmDeciderModule,
        _command: &CommandEnvelope,
        event_store: &E,
        stream_id: &str,
        bounds: ReplayBounds,
    ) -> WasmLoadReplayResult<Self::ReadError, <E as StreamRead<str>>::Error>
    where
        E: StreamRead<str>,
    {
        ReplayContext::from_beginning(event_store, stream_id, bounds)
            .await
            .map_err(WasmLoadReplayError::ReadStream)
    }

    fn snapshot_cadence(&self) -> SnapshotCadence {
        SnapshotCadence::Never
    }

    fn store(&self, _module: &WasmDeciderModule, _stream_id: &str, _position: StreamPosition, _bytes: Vec<u8>) {}
}

impl<S, Sched, F> WithSnapshotStore<'_, S, Sched, F> {
    /// Builds the context a [`WasmSnapshotFailurePolicy`] inspects for one
    /// snapshot failure this execution encountered.
    fn snapshot_failure_context<'ctx, ReadSnapshotError>(
        module: &'ctx WasmDeciderModule,
        command: &'ctx CommandEnvelope,
        stream_id: &'ctx str,
        failure: SnapshotFailure<'ctx, ReadSnapshotError, SnapshotRestoreError>,
    ) -> WasmSnapshotFailureContext<'ctx, ReadSnapshotError> {
        WasmSnapshotFailureContext {
            module_name: module.name().as_str(),
            module_version: module.version().as_str(),
            command_type: command.type_.as_str(),
            stream_id,
            failure,
        }
    }
}

impl<S, Sched, F> sealed::Sealed for WithSnapshotStore<'_, S, Sched, F> {}

impl<S, Sched, F> WasmExecutionSnapshots for WithSnapshotStore<'_, S, Sched, F>
where
    S: SnapshotRead<OpaqueSnapshotPayload, str>
        + SnapshotWrite<OpaqueSnapshotPayload, str>
        + Clone
        + Send
        + Sync
        + 'static,
    Sched: SnapshotTaskScheduler + Sync,
    F: WasmSnapshotFailurePolicy<<S as SnapshotRead<OpaqueSnapshotPayload, str>>::Error> + Sync,
{
    type ReadError = <S as SnapshotRead<OpaqueSnapshotPayload, str>>::Error;

    /// A snapshot the configured [`WasmSnapshotFailurePolicy`] cannot trust,
    /// whether it failed to read or claims a position ahead of the stream, is
    /// routed through that policy. [`SnapshotFailureDecision::Fail`] returns
    /// the concrete failure, matching this execution's behavior before the
    /// policy existed. [`SnapshotFailureDecision::DiscardAndReplay`] discards
    /// the untrusted snapshot and replays the stream from the beginning
    /// instead, exactly as [`trogon_decider_runtime::DeciderRuntime`] does
    /// natively.
    async fn load_replay_context<E>(
        &self,
        module: &WasmDeciderModule,
        command: &CommandEnvelope,
        event_store: &E,
        stream_id: &str,
        bounds: ReplayBounds,
    ) -> WasmLoadReplayResult<Self::ReadError, <E as StreamRead<str>>::Error>
    where
        E: StreamRead<str>,
    {
        let snapshot_id = WasmSnapshotId::new(module.name(), module.version(), stream_id);
        let read = <S as SnapshotRead<OpaqueSnapshotPayload, str>>::read_snapshot(
            self.store,
            ReadSnapshotRequest {
                snapshot_id: snapshot_id.as_str(),
            },
        )
        .await;
        match read {
            Ok(response) => {
                let Some(snapshot) = response.snapshot else {
                    return ReplayContext::from_beginning(event_store, stream_id, bounds)
                        .await
                        .map_err(WasmLoadReplayError::ReadStream);
                };
                let from = ReadFrom::after(snapshot.position).map_err(WasmLoadReplayError::ReadAfterOverflow)?;
                let suffix =
                    read_stream_for_execution(event_store, ReadStreamRequest { stream_id, from }, bounds.read_bound(0))
                        .await
                        .map_err(WasmLoadReplayError::ReadStream)?;
                match ensure_snapshot_not_ahead(snapshot.position, suffix.current_position) {
                    Ok(()) => {
                        return Ok(ReplayContext {
                            stream_events: suffix.events,
                            current_position: suffix.current_position,
                            snapshot_bytes: Some(snapshot.payload.into_bytes()),
                            discarded_snapshot: false,
                        });
                    }
                    Err(ahead) => {
                        let context = Self::snapshot_failure_context(
                            module,
                            command,
                            stream_id,
                            SnapshotFailure::AheadOfStream(ahead),
                        );
                        if self.failure_policy.decide_snapshot_failure(context) == SnapshotFailureDecision::Fail {
                            return Err(WasmLoadReplayError::SnapshotAheadOfStream(ahead));
                        }
                    }
                }
            }
            Err(error) => {
                let context =
                    Self::snapshot_failure_context(module, command, stream_id, SnapshotFailure::ReadFailed(&error));
                if self.failure_policy.decide_snapshot_failure(context) == SnapshotFailureDecision::Fail {
                    return Err(WasmLoadReplayError::ReadSnapshot(error));
                }
            }
        }

        let mut replay = ReplayContext::from_beginning(event_store, stream_id, bounds)
            .await
            .map_err(WasmLoadReplayError::ReadStream)?;
        replay.discarded_snapshot = true;
        Ok(replay)
    }

    fn on_invalid_snapshot(
        &self,
        module: &WasmDeciderModule,
        command: &CommandEnvelope,
        stream_id: &str,
        error: &SnapshotRestoreError,
    ) -> SnapshotFailureDecision {
        self.failure_policy
            .decide_snapshot_failure(Self::snapshot_failure_context(
                module,
                command,
                stream_id,
                SnapshotFailure::InvalidSnapshot(error),
            ))
    }

    fn snapshot_cadence(&self) -> SnapshotCadence {
        self.cadence
    }

    fn store(&self, module: &WasmDeciderModule, stream_id: &str, stream_position: StreamPosition, bytes: Vec<u8>) {
        let snapshot_id = WasmSnapshotId::new(module.name(), module.version(), stream_id);
        schedule_snapshot_write(
            self.task_scheduler,
            self.store,
            snapshot_id,
            Snapshot::new(stream_position, OpaqueSnapshotPayload::new(bytes)),
        );
    }
}

impl<RS, RD, A> From<AdmissionError> for WasmCommandError<RS, RD, A> {
    fn from(error: AdmissionError) -> Self {
        match error {
            AdmissionError::Overloaded(error) => Self::Overloaded(error),
            AdmissionError::Unauthorized(error) => Self::Unauthorized(error),
            AdmissionError::PreconditionConflict(error) => Self::PreconditionConflict(error),
        }
    }
}

impl<E, Sn, G, M> ExecutionAdapter<E, CommandEnvelope, Sn, G> for Wasm<M>
where
    M: Borrow<WasmDeciderModule> + Sync,
    E: StreamRead<str> + StreamAppend<str>,
    Sn: WasmExecutionSnapshots + Sync,
    Sn::ReadError: Send + 'static,
    G: NowV7 + Sync,
{
    type StreamId = str;
    type Pending = (Vec<Event>, Option<Vec<u8>>);
    type Success = WasmCommandSuccess;
    type Error = WasmCommandError<Sn::ReadError, <E as StreamRead<str>>::Error, <E as StreamAppend<str>>::Error>;

    fn write_precondition(&self, command: &CommandEnvelope) -> WritePrecondition {
        self.module
            .borrow()
            .commands()
            .iter()
            .find(|spec| spec.command_type().as_str() == command.type_)
            .map_or(WritePrecondition::StreamUnchanged, WasmCommandSpec::write_precondition)
    }

    fn failure_outcome(error: &Self::Error) -> attribute::DecisionOutcome {
        match error {
            WasmCommandError::Rejected(_) => attribute::DecisionOutcome::Rejected,
            WasmCommandError::Overloaded(_) => attribute::DecisionOutcome::Shed,
            WasmCommandError::Unauthorized(_) => attribute::DecisionOutcome::Denied,
            _ => attribute::DecisionOutcome::Faulted,
        }
    }

    fn append_error(error: <E as StreamAppend<str>>::Error) -> Self::Error {
        WasmCommandError::Append(error)
    }

    async fn prepare(
        &self,
        context: &Attempt<'_, E, CommandEnvelope, Sn, G>,
        observed: &mut Option<StreamPosition>,
    ) -> Result<Prepared<impl Borrow<Self::StreamId> + Send, Self::Pending>, Self::Error> {
        let module = self.module.borrow();
        let declared = context.declared;
        let engine = module.engine().clone();
        let decider_pre = module.decider_pre().clone();
        let command = context.command.clone();
        let phase_context = GuestPhaseContext::new(module, context.command);
        let (store, bindings, stream_id) = spawn_guest(move || {
            let mut store = engine.new_store();
            let bindings = instantiate(&mut store, &decider_pre, &engine, &phase_context)?;
            let stream_id = call_stream_id(&mut store, &bindings, &engine, &command)?;
            Ok((store, bindings, stream_id))
        })
        .await?;

        tracing::Span::current().record(attribute::STREAM_ID, stream_id.as_str());

        // A command that may only create its stream has no history to load: any history at all
        // would already violate the precondition the append is about to be guarded on.
        let replay = if declared == WritePrecondition::NoStream {
            ReplayContext {
                stream_events: Vec::new(),
                current_position: None,
                snapshot_bytes: None,
                discarded_snapshot: false,
            }
        } else {
            context
                .snapshots
                .load_replay_context(
                    module,
                    context.command,
                    context.store,
                    stream_id.as_str(),
                    context.bounds,
                )
                .await?
        };

        *observed = replay.current_position;
        let restoring = replay.snapshot_bytes.is_some();
        let mut discarded_snapshot = replay.discarded_snapshot;
        let (mut guest, mut cursor, precondition) = match start_replay(module, context, store, bindings, replay).await {
            Err(WasmCommandError::InvalidSnapshot(error)) if restoring => {
                let decision = context
                    .snapshots
                    .on_invalid_snapshot(module, context.command, &stream_id, &error);
                if decision == SnapshotFailureDecision::Fail {
                    return Err(WasmCommandError::InvalidSnapshot(error));
                }
                // The suffix and its pinned tail belonged to the rejected snapshot.
                // A fresh read also determines the replacement append precondition.
                discarded_snapshot = true;
                let full = ReplayContext::from_beginning(context.store, &stream_id, context.bounds)
                    .await
                    .map_err(WasmCommandError::ReadStream)?;
                let engine = module.engine().clone();
                let decider_pre = module.decider_pre().clone();
                let phase_context = GuestPhaseContext::new(module, context.command);
                let (store, bindings) = spawn_guest(move || {
                    let mut store = engine.new_store();
                    let bindings = instantiate(&mut store, &decider_pre, &engine, &phase_context)?;
                    Ok((store, bindings))
                })
                .await?;
                *observed = full.current_position;
                start_replay(module, context, store, bindings, full).await?
            }
            result => result?,
        };

        // Everything that can go wrong from here to the end of the walk leaves a live guest session
        // behind, so the loop reports the failure rather than returning through it.
        let replay_failure = loop {
            let Some(next_read) = cursor.next_read() else {
                break None;
            };
            let from = match next_read {
                Ok(from) => from,
                Err(error) => break Some(WasmCommandError::ReadAfterOverflow(error)),
            };
            let read = read_stream_for_execution(
                context.store,
                ReadStreamRequest {
                    stream_id: stream_id.as_str(),
                    from,
                },
                cursor.read_bound(),
            )
            .await;
            let mut chunk = match read {
                Ok(response) => response.events,
                Err(error) => break Some(WasmCommandError::ReadStream(error)),
            };
            cursor.truncate_to_tail(&mut chunk);
            if chunk.is_empty() {
                break None;
            }
            if let Err(exceeded) = ensure_replay_within_limit(context.bounds.limit(), cursor.advance(&chunk)) {
                break Some(WasmCommandError::ReplayLimitExceeded(exceeded));
            }

            guest = fold_chunk(
                guest,
                module.engine().clone(),
                GuestPhaseContext::new(module, context.command),
                to_any_envelopes(chunk),
            )
            .await?;
        };

        if let Some(failure) = replay_failure {
            discard_session(
                guest,
                module.engine().clone(),
                GuestPhaseContext::new(module, context.command),
            )
            .await;
            return Err(failure);
        }

        let snapshot_cadence = context.snapshots.snapshot_cadence();
        let replayed_event_count = cursor.replayed_event_count();
        let engine = module.engine().clone();
        let command = context.command.clone();
        let phase_context = GuestPhaseContext::new(module, context.command);
        let (decided_envelopes, new_snapshot_bytes) = spawn_guest(move || {
            let GuestSession {
                mut store,
                bindings,
                session,
            } = guest;
            let outcome = decide(&mut store, &bindings, &engine, session, &command, &phase_context)
                .and_then(ensure_decided_events_are_non_empty)
                .and_then(|decided_envelopes| {
                    let events_since_snapshot = replayed_event_count.saturating_add(decided_envelopes.len() as u64);
                    if !snapshot_cadence.should_write(events_since_snapshot, discarded_snapshot) {
                        return Ok((decided_envelopes, None));
                    }
                    let new_snapshot_bytes = take_snapshot(&mut store, &bindings, &engine, session, &phase_context)?;
                    Ok((decided_envelopes, new_snapshot_bytes))
                });
            conclude_session(
                &mut store,
                &bindings,
                &engine,
                session,
                &phase_context,
                outcome.as_ref().err(),
            );
            outcome
        })
        .await?;

        let events = encode_events(
            decided_envelopes,
            &context.headers,
            context.command_id,
            context.generator,
        );

        Ok(Prepared {
            stream: stream_id,
            precondition,
            events: events.clone(),
            pending: (events, new_snapshot_bytes),
        })
    }

    fn committed(
        &self,
        context: &Attempt<'_, E, CommandEnvelope, Sn, G>,
        stream_id: &str,
        (events, bytes): Self::Pending,
        stream_position: StreamPosition,
    ) -> Self::Success {
        if let Some(bytes) = bytes {
            context
                .snapshots
                .store(self.module.borrow(), stream_id, stream_position, bytes);
        }
        WasmCommandSuccess {
            stream_position,
            events,
        }
    }
}

#[allow(clippy::type_complexity)]
async fn start_replay<E, Sn, G>(
    module: &WasmDeciderModule,
    context: &Attempt<'_, E, CommandEnvelope, Sn, G>,
    mut store: Store<crate::engine::GuestState>,
    bindings: host::Decider,
    replay: ReplayContext,
) -> Result<
    (GuestSession, ReplayCursor, StreamWritePrecondition),
    WasmCommandError<Sn::ReadError, <E as StreamRead<str>>::Error, <E as StreamAppend<str>>::Error>,
>
where
    E: StreamRead<str> + StreamAppend<str>,
    Sn: WasmExecutionSnapshots,
    Sn::ReadError: Send + 'static,
{
    let ReplayContext {
        stream_events,
        current_position,
        snapshot_bytes,
        ..
    } = replay;
    let mut cursor = ReplayCursor::new(context.bounds, current_position);
    let mut first_chunk = stream_events;
    cursor.truncate_to_tail(&mut first_chunk);
    ensure_replay_within_limit(context.bounds.limit(), cursor.advance(&first_chunk))
        .map_err(WasmCommandError::ReplayLimitExceeded)?;

    let precondition = context.resolve_precondition(current_position)?;

    let engine = module.engine().clone();
    let phase_context = GuestPhaseContext::new(module, context.command);
    let first_envelopes = to_any_envelopes(first_chunk);
    let guest = spawn_guest(move || {
        let session = create_session(
            &mut store,
            &bindings,
            &engine,
            snapshot_bytes.as_deref(),
            &phase_context,
        )?;
        match replay_events(
            &mut store,
            &bindings,
            &engine,
            session,
            &first_envelopes,
            &phase_context,
        ) {
            Ok(()) => Ok(GuestSession {
                store,
                bindings,
                session,
            }),
            Err(error) => {
                conclude_session(&mut store, &bindings, &engine, session, &phase_context, Some(&error));
                Err(error)
            }
        }
    })
    .await?;

    Ok((guest, cursor, precondition))
}

/// Runs a synchronous, guest-touching closure on a blocking thread pool so it
/// never occupies the async executor for the duration of its fuel and epoch
/// budget. See the module-level doc comment for why this is necessary.
async fn spawn_guest<T, ReadSnapshotError, ReadStreamError, AppendStreamError>(
    task: impl FnOnce() -> Result<T, WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>>
    + Send
    + 'static,
) -> Result<T, WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>>
where
    T: Send + 'static,
    ReadSnapshotError: Send + 'static,
    ReadStreamError: Send + 'static,
    AppendStreamError: Send + 'static,
{
    match tokio::task::spawn_blocking(task).await {
        Ok(result) => result,
        Err(join_error) => Err(WasmCommandError::Blocking(join_error)),
    }
}

fn is_epoch_deadline_exceeded(error: &wasmtime::Error) -> bool {
    matches!(error.downcast_ref::<wasmtime::Trap>(), Some(wasmtime::Trap::Interrupt))
}

/// Classifies a wasmtime call failure, surfacing an epoch-deadline interrupt
/// as [`WasmCommandError::DeadlineExceeded`] and delegating every other
/// failure to `fallback`.
fn map_trap<ReadSnapshotError, ReadStreamError, AppendStreamError>(
    error: wasmtime::Error,
    fallback: impl FnOnce(wasmtime::Error) -> WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>,
) -> WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError> {
    if is_epoch_deadline_exceeded(&error) {
        WasmCommandError::DeadlineExceeded(error)
    } else {
        fallback(error)
    }
}

fn instantiate<ReadSnapshotError, ReadStreamError, AppendStreamError>(
    store: &mut Store<crate::engine::GuestState>,
    decider_pre: &host::DeciderPre<crate::engine::GuestState>,
    engine: &WasmDeciderEngine,
    context: &GuestPhaseContext,
) -> Result<host::Decider, WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>> {
    let span = tracing::info_span!(
        span::DECIDER_WASM_INSTANTIATE,
        module_name = %context.module_name,
        module_version = %context.module_version,
        command_type = %context.command_type,
        guest_phase = attribute::GuestPhase::Instantiate.as_str(),
        trap_classification = tracing::field::Empty,
    );
    span.in_scope(|| {
        let fuel_budget = engine.config().fuel_per_call();
        engine
            .arm_guest_call(store, fuel_budget, engine.config().epoch_ticks_per_call())
            .map_err(WasmCommandError::Trap)?;
        let start = Instant::now();
        let result = decider_pre.instantiate(&mut *store);
        let duration = start.elapsed();
        let fuel_consumed = phase_fuel_consumed(store, fuel_budget);
        record_phase_metrics(context, attribute::GuestPhase::Instantiate, duration, fuel_consumed);
        result.map_err(|error| {
            let classification = trap_classification(&error);
            span.record(attribute::TRAP_CLASSIFICATION, classification.as_str());
            record_phase_trap(context, attribute::GuestPhase::Instantiate, classification);
            map_trap(error, WasmCommandError::Instantiate)
        })
    })
}

fn call_stream_id<T, ReadSnapshotError, ReadStreamError, AppendStreamError>(
    store: &mut Store<T>,
    bindings: &host::Decider,
    engine: &WasmDeciderEngine,
    command: &CommandEnvelope,
) -> Result<String, WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>> {
    engine
        .arm_guest_call(
            store,
            engine.config().fuel_per_call(),
            engine.config().epoch_ticks_per_call(),
        )
        .map_err(WasmCommandError::Trap)?;
    host::call_stream_id(bindings, store, command)
        .map_err(|error| map_trap(error, WasmCommandError::Trap))?
        .map_err(|error| WasmCommandError::StreamId(error.into()))
}

fn create_session<T, ReadSnapshotError, ReadStreamError, AppendStreamError>(
    store: &mut Store<T>,
    bindings: &host::Decider,
    engine: &WasmDeciderEngine,
    snapshot: Option<&[u8]>,
    context: &GuestPhaseContext,
) -> Result<host::Session, WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>> {
    let span = tracing::info_span!(
        span::DECIDER_WASM_INSTANTIATE,
        module_name = %context.module_name,
        module_version = %context.module_version,
        command_type = %context.command_type,
        guest_phase = attribute::GuestPhase::Instantiate.as_str(),
        trap_classification = tracing::field::Empty,
    );
    span.in_scope(|| {
        let fuel_budget = engine.config().fuel_per_call();
        engine
            .arm_guest_call(store, fuel_budget, engine.config().epoch_ticks_per_call())
            .map_err(WasmCommandError::Trap)?;
        let start = Instant::now();
        let result = host::create_session(bindings, store, snapshot);
        let duration = start.elapsed();
        let fuel_consumed = phase_fuel_consumed(store, fuel_budget);
        record_phase_metrics(context, attribute::GuestPhase::Instantiate, duration, fuel_consumed);
        result
            .map_err(|error| {
                let classification = trap_classification(&error);
                span.record(attribute::TRAP_CLASSIFICATION, classification.as_str());
                record_phase_trap(context, attribute::GuestPhase::Instantiate, classification);
                map_trap(error, WasmCommandError::Trap)
            })?
            .map_err(WasmCommandError::InvalidSnapshot)
    })
}

fn replay_events<T, ReadSnapshotError, ReadStreamError, AppendStreamError>(
    store: &mut Store<T>,
    bindings: &host::Decider,
    engine: &WasmDeciderEngine,
    session: host::Session,
    events: &[AnyEnvelope],
    context: &GuestPhaseContext,
) -> Result<(), WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>> {
    if events.is_empty() {
        return Ok(());
    }
    let span = tracing::info_span!(
        span::DECIDER_WASM_REPLAY,
        module_name = %context.module_name,
        module_version = %context.module_version,
        command_type = %context.command_type,
        guest_phase = attribute::GuestPhase::Replay.as_str(),
        trap_classification = tracing::field::Empty,
    );
    span.in_scope(|| {
        let fuel_budget = replay_fuel(engine.config().fuel_per_call(), events.len());
        engine
            .arm_guest_call(
                store,
                fuel_budget,
                replay_epoch_ticks(engine.config().epoch_ticks_per_call(), events.len()),
            )
            .map_err(WasmCommandError::Trap)?;
        let start = Instant::now();
        let result = host::evolve(bindings, store, session, events);
        let duration = start.elapsed();
        let fuel_consumed = phase_fuel_consumed(store, fuel_budget);
        record_phase_metrics(context, attribute::GuestPhase::Replay, duration, fuel_consumed);
        match result {
            Ok(inner) => inner.map_err(WasmCommandError::Evolve),
            Err(error) => {
                let classification = trap_classification(&error);
                span.record(attribute::TRAP_CLASSIFICATION, classification.as_str());
                record_phase_trap(context, attribute::GuestPhase::Replay, classification);
                Err(map_trap(error, WasmCommandError::Trap))
            }
        }
    })
}

/// Fuel budget for one batched replay `evolve` call.
///
/// The batch grows with stream length while `fuel_per_call` is fixed, so a
/// flat budget would trap legitimate commands on long streams. Scaling
/// linearly keeps fuel a per-event bound, which is the guarantee the sandbox
/// actually needs.
fn replay_fuel(fuel_per_call: u64, event_count: usize) -> u64 {
    u64::try_from(event_count)
        .map(|count| fuel_per_call.saturating_mul(count))
        .unwrap_or(u64::MAX)
}

/// Epoch tick budget for one batched replay `evolve` call, scaled the same
/// way as [`replay_fuel`] so a long replay gets a proportionally larger
/// wall-clock allowance instead of tripping the single-call deadline.
fn replay_epoch_ticks(epoch_ticks_per_call: u64, event_count: usize) -> u64 {
    u64::try_from(event_count)
        .map(|count| epoch_ticks_per_call.saturating_mul(count))
        .unwrap_or(u64::MAX)
}

fn decide<T, ReadSnapshotError, ReadStreamError, AppendStreamError>(
    store: &mut Store<T>,
    bindings: &host::Decider,
    engine: &WasmDeciderEngine,
    session: host::Session,
    command: &CommandEnvelope,
    context: &GuestPhaseContext,
) -> Result<Vec<AnyEnvelope>, WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>> {
    let span = tracing::info_span!(
        span::DECIDER_WASM_DECIDE,
        module_name = %context.module_name,
        module_version = %context.module_version,
        command_type = %context.command_type,
        guest_phase = attribute::GuestPhase::Decide.as_str(),
        decision_outcome = tracing::field::Empty,
        trap_classification = tracing::field::Empty,
    );
    span.in_scope(|| {
        let fuel_budget = engine.config().fuel_per_call();
        engine
            .arm_guest_call(store, fuel_budget, engine.config().epoch_ticks_per_call())
            .map_err(WasmCommandError::Trap)?;
        let start = Instant::now();
        let result = host::decide(bindings, store, session, command);
        let duration = start.elapsed();
        let fuel_consumed = phase_fuel_consumed(store, fuel_budget);
        record_phase_metrics(context, attribute::GuestPhase::Decide, duration, fuel_consumed);
        match result {
            Ok(inner) => {
                let decision_outcome = match &inner {
                    Ok(_) => attribute::DecisionOutcome::Decided,
                    Err(DecideError::Rejected(_)) => attribute::DecisionOutcome::Rejected,
                    Err(DecideError::Faulted(_)) => attribute::DecisionOutcome::Faulted,
                };
                span.record(attribute::DECISION_OUTCOME, decision_outcome.as_str());
                inner.map_err(map_decide_error)
            }
            Err(error) => {
                let classification = trap_classification(&error);
                span.record(attribute::TRAP_CLASSIFICATION, classification.as_str());
                record_phase_trap(context, attribute::GuestPhase::Decide, classification);
                Err(map_trap(error, WasmCommandError::Trap))
            }
        }
    })
}

fn map_decide_error<ReadSnapshotError, ReadStreamError, AppendStreamError>(
    error: DecideError,
) -> WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError> {
    match error {
        DecideError::Rejected(detail) => WasmCommandError::Rejected(detail.into()),
        DecideError::Faulted(detail) => WasmCommandError::Faulted(detail.into()),
    }
}

/// Enforces the WIT `decide` contract's non-empty invariant (see `world.wit`)
/// on the host side, rejecting a guest's `Ok([])` before it can reach
/// snapshotting or the stream append.
fn ensure_decided_events_are_non_empty<ReadSnapshotError, ReadStreamError, AppendStreamError>(
    decided_envelopes: Vec<AnyEnvelope>,
) -> Result<Vec<AnyEnvelope>, WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>> {
    if decided_envelopes.is_empty() {
        Err(WasmCommandError::EmptyDecision)
    } else {
        Ok(decided_envelopes)
    }
}

/// Captures the provisional state of the complete guest decision.
fn take_snapshot<T, ReadSnapshotError, ReadStreamError, AppendStreamError>(
    store: &mut Store<T>,
    bindings: &host::Decider,
    engine: &WasmDeciderEngine,
    session: host::Session,
    context: &GuestPhaseContext,
) -> Result<Option<Vec<u8>>, WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>> {
    let span = tracing::info_span!(
        span::DECIDER_WASM_SNAPSHOT,
        module_name = %context.module_name,
        module_version = %context.module_version,
        command_type = %context.command_type,
        guest_phase = attribute::GuestPhase::Snapshot.as_str(),
        trap_classification = tracing::field::Empty,
    );
    span.in_scope(|| {
        let fuel_budget = engine.config().fuel_per_call();
        engine
            .arm_guest_call(store, fuel_budget, engine.config().epoch_ticks_per_call())
            .map_err(WasmCommandError::Trap)?;
        let start = Instant::now();
        let result = host::snapshot(bindings, store, session);
        let duration = start.elapsed();
        let fuel_consumed = phase_fuel_consumed(store, fuel_budget);
        record_phase_metrics(context, attribute::GuestPhase::Snapshot, duration, fuel_consumed);
        result.map_err(|error| {
            let classification = trap_classification(&error);
            span.record(attribute::TRAP_CLASSIFICATION, classification.as_str());
            record_phase_trap(context, attribute::GuestPhase::Snapshot, classification);
            map_trap(error, WasmCommandError::Trap)
        })
    })
}

/// A live guest session between the reads of a chunked replay.
///
/// Each chunk is folded by its own guest call on the blocking pool while the reads between them
/// happen on the async executor, so the three handles cross that boundary together, over and over,
/// until the walk reaches the pinned tail.
struct GuestSession {
    store: Store<crate::engine::GuestState>,
    bindings: host::Decider,
    session: host::Session,
}

/// Folds one replay chunk into the session, concluding the session if the fold fails.
///
/// Concluding here rather than at the call site is what keeps the WIT `session` destructor
/// guaranteed: a failed fold has no session left to hand back, so nothing downstream could run it.
async fn fold_chunk<ReadSnapshotError, ReadStreamError, AppendStreamError>(
    guest: GuestSession,
    engine: WasmDeciderEngine,
    context: GuestPhaseContext,
    envelopes: Vec<AnyEnvelope>,
) -> Result<GuestSession, WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>>
where
    ReadSnapshotError: Send + 'static,
    ReadStreamError: Send + 'static,
    AppendStreamError: Send + 'static,
{
    spawn_guest(move || {
        let GuestSession {
            mut store,
            bindings,
            session,
        } = guest;
        match replay_events(&mut store, &bindings, &engine, session, &envelopes, &context) {
            Ok(()) => Ok(GuestSession {
                store,
                bindings,
                session,
            }),
            Err(error) => {
                conclude_session(&mut store, &bindings, &engine, session, &context, Some(&error));
                Err(error)
            }
        }
    })
    .await
}

/// Concludes a session abandoned part-way through a chunked replay.
///
/// The guest is blameless here: what failed was a read the host issued between two chunks, and it
/// still has a destructor owed to it. A failure to even reach the blocking pool is discarded for
/// the same reason [`drop_session_discarding_trap`] discards a destructor trap.
async fn discard_session(guest: GuestSession, engine: WasmDeciderEngine, context: GuestPhaseContext) {
    let _ =
        spawn_guest::<(), std::convert::Infallible, std::convert::Infallible, std::convert::Infallible>(move || {
            let GuestSession {
                mut store,
                bindings,
                session,
            } = guest;
            drop_session_discarding_trap(&mut store, &bindings, &engine, session, &context);
            Ok(())
        })
        .await;
}

/// Disposes a guest session once the command's outcome is determined, whether
/// it decided events, rejected, or faulted. The one exception is a guest that
/// already trapped: a trapped component instance cannot be reentered, so
/// attempting the destructor would only re-count the same trap under the
/// `drop` phase.
fn conclude_session<T, ReadSnapshotError, ReadStreamError, AppendStreamError>(
    store: &mut Store<T>,
    bindings: &host::Decider,
    engine: &WasmDeciderEngine,
    session: host::Session,
    context: &GuestPhaseContext,
    error: Option<&WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>>,
) {
    if matches!(
        error,
        Some(WasmCommandError::Trap(_) | WasmCommandError::DeadlineExceeded(_))
    ) {
        return;
    }
    drop_session_discarding_trap(store, bindings, engine, session, context);
}

/// Drops a guest session after the command outcome it belongs to is already
/// determined. The host has the events or command error from [`decide`]
/// and any state [`take_snapshot`] serialized.
///
/// Unlike every guest call before it in this flow, the WIT `session`
/// resource's destructor is real guest code (per the `resource session`
/// contract in `world.wit`), so it needs its own fresh fuel and epoch budget
/// here rather than running on whatever `decide` or `snapshot` left behind.
/// Returns the trap instead of propagating it as a [`WasmCommandError`]: by
/// the time this runs, the guest has nothing left to contribute to the
/// command's outcome, so a destructor trap must not discard it.
fn drop_session_after_decide<T>(
    store: &mut Store<T>,
    bindings: &host::Decider,
    engine: &WasmDeciderEngine,
    session: host::Session,
) -> wasmtime::Result<()> {
    engine.arm_guest_call(
        store,
        engine.config().fuel_per_call(),
        engine.config().epoch_ticks_per_call(),
    )?;
    host::drop_session(bindings, store, session)
}

/// Runs [`drop_session_after_decide`] and, when it fails, records the trap
/// under [`attribute::GuestPhase::Drop`] and logs it instead of failing the
/// command whose outcome is already decided.
fn drop_session_discarding_trap<T>(
    store: &mut Store<T>,
    bindings: &host::Decider,
    engine: &WasmDeciderEngine,
    session: host::Session,
    context: &GuestPhaseContext,
) {
    if let Err(error) = drop_session_after_decide(store, bindings, engine, session) {
        let classification = trap_classification(&error);
        record_phase_trap(context, attribute::GuestPhase::Drop, classification);
        tracing::warn!(
            module_name = %context.module_name,
            module_version = %context.module_version,
            command_type = %context.command_type,
            trap_classification = classification.as_str(),
            error = %error,
            "wasm decider session destructor trapped after its command outcome was already decided; keeping the decided outcome"
        );
    }
}

fn to_any_envelopes(stream_events: Vec<trogon_decider_runtime::StreamEvent>) -> Vec<AnyEnvelope> {
    stream_events
        .into_iter()
        .map(|stream_event| AnyEnvelope {
            type_: stream_event.event.r#type,
            payload: stream_event.event.content,
        })
        .collect()
}

fn encode_events<G>(
    envelopes: Vec<AnyEnvelope>,
    headers: &Headers,
    command_id: Option<CommandId>,
    event_id_generator: &G,
) -> Vec<Event>
where
    G: NowV7,
{
    envelopes
        .into_iter()
        .enumerate()
        .map(|(index, envelope)| Event {
            id: match command_id {
                Some(command_id) => command_id.event_id(index),
                None => EventId::new(event_id_generator.now_v7()),
            },
            r#type: envelope.type_,
            content: envelope.payload,
            headers: headers.clone(),
        })
        .collect()
}

fn ensure_snapshot_not_ahead(
    snapshot_position: StreamPosition,
    current_position: Option<StreamPosition>,
) -> Result<(), SnapshotAheadOfStreamError> {
    match current_position {
        Some(stream_position) if snapshot_position <= stream_position => Ok(()),
        stream_position => Err(SnapshotAheadOfStreamError {
            snapshot_position,
            stream_position,
        }),
    }
}

fn schedule_snapshot_write<S, Sched>(
    task_scheduler: &Sched,
    snapshot_store: &S,
    snapshot_id: WasmSnapshotId,
    snapshot: Snapshot<OpaqueSnapshotPayload>,
) where
    S: SnapshotWrite<OpaqueSnapshotPayload, str> + Clone + Send + Sync + 'static,
    Sched: SnapshotTaskScheduler,
{
    let snapshot_store = snapshot_store.clone();
    let snapshot_id_for_log = snapshot_id.to_string();
    task_scheduler.schedule(async move {
        if let Err(source) = snapshot_store
            .write_snapshot(WriteSnapshotRequest {
                snapshot_id: snapshot_id.as_str(),
                snapshot,
            })
            .await
        {
            tracing::warn!(snapshot_id = %snapshot_id_for_log, error = %source, "failed to write wasm decider snapshot");
        }
    });
}

#[cfg(test)]
mod tests;
