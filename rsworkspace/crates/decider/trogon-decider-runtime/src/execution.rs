//! Runtime boundary for applying decider commands to event streams.
//!
//! Deciders define pure domain behavior: how to identify a stream, rebuild
//! state from events, and decide which new events a command should emit. This
//! module owns the runtime contract around that pure core: load stream history,
//! replay it into state, evaluate the command, encode the decided events, and
//! append them with the correct stream write precondition.
//!
//! Keeping this orchestration here gives storage adapters a narrow job: read
//! and append event envelopes. It also keeps command failures tied to the phase
//! that produced them, so callers can distinguish domain rejection, replay
//! failure, codec failure, and storage failure without losing the concrete
//! source error.

mod admission_error;
mod encode_error;
mod replay_error;
/// Shared command coordination and adapter contracts.
pub mod runtime;
mod store_error;
use runtime::{Attempt, ExecutionAdapter, Prepared};
pub use runtime::{DeciderRuntime, Invocation};

pub use admission_error::AdmissionError;
pub use encode_error::EncodeError;
pub use replay_error::ReplayError;
pub use store_error::StoreError;

use crate::constants::METER_NAME;
use crate::snapshot::{
    DecideSnapshot, ReadSnapshotRequest, Snapshot, SnapshotDecision, SnapshotPolicy, SnapshotRead, SnapshotType,
    SnapshotWrite, WriteSnapshotRequest,
};
use crate::stream::{
    ReadAfterOverflowError, ReadFrom, ReadStreamRequest, ReadStreamResponse, StreamAppend, StreamPosition, StreamRead,
    StreamWritePrecondition,
};
use crate::{
    Decider, Event, EventDecode, EventEncode, EventId, EventIdentity, EventType, Events, Evolve, EvolveError,
    ReplayBounds, ReplayCursor, ReplayLimit, StreamEvent, WritePrecondition,
};
use std::convert::Infallible;
use trogon_decider::{DecisionError, SnapshotRestoreError, StateSnapshot, Terminal};
use trogon_decider_engine::{evaluate_decision, terminal_reason};
use trogon_semconv::{attribute, metric, span};
use trogon_std::NowV7;

use opentelemetry::metrics::Counter;
use opentelemetry::{KeyValue, global};
use tracing::Instrument;

use std::{
    borrow::Borrow,
    future::Future,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Counters recorded for command execution's replay, snapshot read, snapshot
/// write, and conflict retry phases.
struct ExecutionMetrics {
    replay_events: Counter<u64>,
    snapshot_reads: Counter<u64>,
    snapshot_writes: Counter<u64>,
    conflict_retries: Counter<u64>,
}

impl ExecutionMetrics {
    fn new() -> Self {
        let meter = global::meter(METER_NAME);
        Self {
            replay_events: metric::build_decider_replay_events(&meter),
            snapshot_reads: metric::build_decider_snapshot_reads(&meter),
            snapshot_writes: metric::build_decider_snapshot_writes(&meter),
            conflict_retries: metric::build_decider_command_conflict_retries(&meter),
        }
    }
}

static METRICS: OnceLock<ExecutionMetrics> = OnceLock::new();

fn metrics() -> &'static ExecutionMetrics {
    METRICS.get_or_init(ExecutionMetrics::new)
}

fn write_precondition_attribute(precondition: StreamWritePrecondition) -> attribute::WritePrecondition {
    match precondition {
        StreamWritePrecondition::Any => attribute::WritePrecondition::Any,
        StreamWritePrecondition::StreamExists => attribute::WritePrecondition::StreamExists,
        StreamWritePrecondition::NoStream => attribute::WritePrecondition::NoStream,
        StreamWritePrecondition::At(_) => attribute::WritePrecondition::At,
    }
}

/// Resolves the two orthogonal concurrency inputs into the single guard the store checks.
///
/// `declared` is the command's compile-time requirement; `expected_revision` is a client's
/// per-request assertion, present only when the caller read the stream itself. A caller's
/// revision is always read before the host replays, and stream positions are monotonic, so
/// `expected_revision <= observed`: honoring it can cause a rejection but never a wrongly
/// accepted write. [`WritePrecondition::NoStream`] is the one variant it cannot strengthen,
/// because "the stream must not exist" and "the stream must be at revision p" are jointly
/// unsatisfiable rather than merely redundant.
///
/// A revision that exceeds `observed` breaks that ordering rather than merely tightening the
/// guard, so it is rejected as [`RevisionAheadOfStream`] instead of forwarded to the store.
pub fn resolve_write_precondition(
    declared: WritePrecondition,
    expected_revision: Option<StreamPosition>,
    observed: Option<StreamPosition>,
) -> Result<StreamWritePrecondition, PreconditionConflictError> {
    match (declared, expected_revision) {
        (WritePrecondition::StreamUnchanged, None) => Ok(observed.into()),
        (WritePrecondition::NoStream, None) => Ok(StreamWritePrecondition::NoStream),
        (WritePrecondition::StreamExists, None) => Ok(StreamWritePrecondition::StreamExists),
        (WritePrecondition::Any, None) => Ok(StreamWritePrecondition::Any),

        (WritePrecondition::NoStream, Some(_)) => Err(PreconditionConflictError::CreateWithRevision),
        (
            WritePrecondition::StreamUnchanged | WritePrecondition::StreamExists | WritePrecondition::Any,
            Some(expected),
        ) => {
            if observed.is_none_or(|observed| expected > observed) {
                return Err(PreconditionConflictError::RevisionAheadOfStream(
                    RevisionAheadOfStream { expected, observed },
                ));
            }
            Ok(StreamWritePrecondition::At(expected))
        }
    }
}

fn decision_outcome_for_error<D, EV, RS, RD, A, ET, EE, DE, S: Terminal, R>(
    error: &CommandError<D, EV, RS, RD, A, ET, EE, DE, S, R>,
) -> attribute::DecisionOutcome {
    match error {
        CommandError::Decision(DecisionError::Terminal { .. } | DecisionError::Rejected(_)) => {
            attribute::DecisionOutcome::Rejected
        }
        CommandError::Admission(AdmissionError::Overloaded(_)) => attribute::DecisionOutcome::Shed,
        CommandError::Admission(AdmissionError::Unauthorized(_)) => attribute::DecisionOutcome::Denied,
        _ => attribute::DecisionOutcome::Faulted,
    }
}

fn record_snapshot_read_outcome(span: &tracing::Span, outcome: attribute::SnapshotOutcome) {
    span.record(attribute::SNAPSHOT_OUTCOME, outcome.as_str());
    metrics()
        .snapshot_reads
        .add(1, &[KeyValue::new(attribute::SNAPSHOT_OUTCOME, outcome.as_str())]);
}
type CommandEventTypeError<C> = <<C as Decider>::Event as EventType>::Error;
type CommandEventPayloadEncodeError<C> = <<C as Decider>::Event as EventEncode>::Error;
type CommandEventDecodeError<C> = <<C as Decider>::Event as EventDecode>::Error;
type CommandReadStreamError<E, C> = <E as StreamRead<<C as Decider>::StreamId>>::Error;
type CommandAppendStreamError<E, C> = <E as StreamAppend<<C as Decider>::StreamId>>::Error;
type CommandSnapshotPayload<C> = <<C as Decider>::State as StateSnapshot>::Payload;
type CommandReadSnapshotError<S, C> = <S as SnapshotRead<CommandSnapshotPayload<C>, <C as Decider>::StreamId>>::Error;

/// Schedules best-effort snapshot writes without erasing the task future type.
///
/// Snapshot execution owns the async block that writes the snapshot. A generic
/// scheduler keeps that future concrete instead of forcing every runtime adapter
/// through a boxed `dyn Future`.
pub trait SnapshotTaskScheduler {
    /// Schedules `task` to run, without blocking the caller on its completion.
    fn schedule<F>(&self, task: F)
    where
        F: Future<Output = ()> + Send + 'static;

    /// Waits for every snapshot write this scheduler has accepted to finish.
    ///
    /// The default implementation resolves immediately. Schedulers that defer
    /// writes to work they do not track have nothing to wait for; schedulers
    /// that do track outstanding writes, such as
    /// [`DrainableSnapshotTaskScheduler`], override this to await them.
    fn drain(&self) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
}

/// Schedules snapshot writes on the ambient Tokio runtime without tracking them.
///
/// This scheduler is fire-and-forget: [`Self::drain`] uses the trait default
/// and resolves immediately, even while writes are still in flight. Hosts that
/// need to await outstanding snapshot writes before teardown should use
/// [`DrainableSnapshotTaskScheduler`] instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokioSnapshotTaskScheduler;

impl SnapshotTaskScheduler for TokioSnapshotTaskScheduler {
    fn schedule<F>(&self, task: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::error!("Tokio snapshot task scheduler requires an active Tokio runtime");
            return;
        };

        drop(handle.spawn(task));
    }
}

#[derive(Debug, Default)]
struct SnapshotTaskTracker {
    in_flight: AtomicUsize,
    idle: tokio::sync::Notify,
}

/// Reserves one in-flight slot on construction and releases it on drop.
///
/// Tying the release to `Drop` rather than to normal completion keeps the
/// in-flight count accurate when the wrapped task panics: unwinding still
/// drops this guard, so the counter is decremented and waiters are notified
/// exactly once regardless of how the task ends.
#[derive(Debug)]
struct SnapshotTaskGuard {
    tasks: Arc<SnapshotTaskTracker>,
}

impl SnapshotTaskGuard {
    fn new(tasks: Arc<SnapshotTaskTracker>) -> Self {
        tasks.in_flight.fetch_add(1, Ordering::SeqCst);
        Self { tasks }
    }
}

impl Drop for SnapshotTaskGuard {
    fn drop(&mut self) {
        if self.tasks.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.tasks.idle.notify_waiters();
        }
    }
}

/// Schedules snapshot writes on the ambient Tokio runtime and tracks them so
/// hosts can await outstanding writes before teardown.
///
/// Every scheduled task increments an in-flight counter and decrements it on
/// completion. [`Self::drain`] waits until that counter reaches zero. Clone
/// this scheduler to share the same in-flight tracking between the executions
/// that schedule writes and the host that drains them; cloning is cheap, it
/// only bumps a reference count.
#[derive(Debug, Clone, Default)]
pub struct DrainableSnapshotTaskScheduler {
    tasks: Arc<SnapshotTaskTracker>,
}

impl DrainableSnapshotTaskScheduler {
    /// Creates a scheduler with no in-flight snapshot writes.
    pub fn new() -> Self {
        Self::default()
    }
}

impl SnapshotTaskScheduler for DrainableSnapshotTaskScheduler {
    fn schedule<F>(&self, task: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::error!("Tokio snapshot task scheduler requires an active Tokio runtime");
            return;
        };

        let guard = SnapshotTaskGuard::new(Arc::clone(&self.tasks));
        drop(handle.spawn(async move {
            let _guard = guard;
            task.await;
        }));
    }

    fn drain(&self) -> impl Future<Output = ()> + Send {
        let tasks = Arc::clone(&self.tasks);
        async move {
            loop {
                let idle = tasks.idle.notified();
                if tasks.in_flight.load(Ordering::SeqCst) == 0 {
                    break;
                }
                idle.await;
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
/// Runs snapshot tasks to completion before returning.
///
/// This scheduler is test support. It runs the task on a helper thread so sync
/// tests can call `block_on(runtime.execute(&command).into_future())` without entering the futures
/// executor recursively. Tokio-backed stores should use
/// `TokioSnapshotTaskScheduler` so their async I/O runs inside the runtime they
/// require.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImmediateSnapshotTaskScheduler;

#[cfg(any(test, feature = "test-support"))]
impl SnapshotTaskScheduler for ImmediateSnapshotTaskScheduler {
    fn schedule<F>(&self, task: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let handle = std::thread::spawn(move || futures::executor::block_on(task));
        if handle.join().is_err() {
            tracing::warn!("test snapshot task panicked");
        }
    }
}

/// The result of one acknowledged command.
///
/// Callers can move out each field. Constructing a result from recorded events
/// requires [`CommandSuccess::recover`] to replay the batch.
///
/// ```compile_fail,E0639
/// use trogon_decider_runtime::{CommandSuccess, Events, StreamPosition, Terminal};
///
/// fn fabricate<S: Terminal>(state: S, stream_position: StreamPosition, events: Events<u64>) -> CommandSuccess<S, u64> {
///     CommandSuccess { stream_position, events, state, terminal_reason: None }
/// }
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub struct CommandSuccess<State: Terminal, Event> {
    /// The stream position after the append.
    pub stream_position: StreamPosition,
    /// The domain events acknowledged by the store.
    pub events: Events<Event>,
    /// The state after applying the acknowledged events.
    pub state: State,
    /// How this command ended the stream, or `None` if it remains open.
    pub terminal_reason: Option<State::Reason>,
}

impl<State: Terminal, Event> CommandSuccess<State, Event> {
    /// Recovers an acknowledged append by replaying its batch from the prior state.
    ///
    /// The caller identifies the stored batch and its final position. Recovery
    /// derives the resulting state without admitting the command a second time.
    #[allow(
        clippy::disallowed_methods,
        reason = "recovery replays stored events without deciding again"
    )]
    pub fn recover(
        mut state: State,
        events: Events<Event>,
        stream_position: StreamPosition,
    ) -> Result<Self, State::Error>
    where
        State: Evolve<Event>,
    {
        for event in events.iter() {
            state = state.evolve(event)?;
        }
        let terminal_reason = terminal_reason(&state);
        Ok(Self {
            stream_position,
            events,
            state,
            terminal_reason,
        })
    }
}

/// A command result together with the stream high-watermark the execution's
/// last replay observed, `None` when the stream was empty or never read.
#[derive(Debug)]
pub struct ObservedExecution<R> {
    /// What [`DeciderRuntime::execute`] returns.
    pub result: R,
    /// The high-watermark the last replay decided against.
    pub observed: Option<StreamPosition>,
}

/// [`DeciderRuntime::execute`] returns either a [`CommandSuccess`] or a [`CommandError`].
///
/// Command execution is the first layer that knows which phase failed, so this
/// type keeps phase information here instead of forcing storage traits to wrap
/// their own errors. The operation errors stay concrete and separate to preserve
/// compiler diagnostics and avoid boxing or a lossy shared infrastructure enum.
pub type CommandResult<
    C,
    ReadSnapshotError,
    ReadStreamError,
    AppendStreamError,
    RestoreError = std::convert::Infallible,
> = Result<
    CommandSuccess<<C as Decider>::State, <C as Decider>::Event>,
    CommandError<
        <C as Decider>::DecideError,
        EvolveError<C>,
        ReadSnapshotError,
        ReadStreamError,
        AppendStreamError,
        CommandEventTypeError<C>,
        CommandEventPayloadEncodeError<C>,
        CommandEventDecodeError<C>,
        <C as Decider>::State,
        RestoreError,
    >,
>;

type NativeError<C, E, S> = CommandError<
    <C as Decider>::DecideError,
    EvolveError<C>,
    <S as ExecutionSnapshots<C>>::ReadError,
    CommandReadStreamError<E, C>,
    CommandAppendStreamError<E, C>,
    CommandEventTypeError<C>,
    CommandEventPayloadEncodeError<C>,
    CommandEventDecodeError<C>,
    <C as Decider>::State,
    <S as ExecutionSnapshots<C>>::RestoreError,
>;

/// The stage that failed while executing a command.
///
/// Match the outer variant to choose a recovery policy. The inner error
/// identifies the operation and retains its concrete cause. In particular,
/// [`ReplayError::Evolve`] concerns recorded history, while
/// [`DecisionError::Evolve`] concerns a proposed event that was never appended.
#[derive(thiserror::Error)]
pub enum CommandError<
    DecideError,
    EvolveError,
    ReadSnapshotError,
    ReadStreamError,
    AppendStreamError,
    EventTypeError,
    PayloadEncodeError,
    DecodeError,
    State: Terminal,
    RestoreError = std::convert::Infallible,
> {
    /// The runtime refused the command or its requested write precondition.
    #[error("{0}")]
    Admission(#[from] AdmissionError),
    /// A snapshot or stream operation failed.
    #[error("{0}")]
    Store(#[from] StoreError<ReadSnapshotError, ReadStreamError, AppendStreamError>),
    /// The runtime could not rebuild state from recorded history.
    #[error("{0}")]
    Replay(#[from] ReplayError<EvolveError, DecodeError, RestoreError>),
    /// The decider rejected the command or could not apply its proposed events.
    #[error("{0}")]
    Decision(#[from] DecisionError<DecideError, EvolveError, State>),
    /// A proposed event could not be prepared for storage.
    #[error("{0}")]
    Encode(#[from] EncodeError<EventTypeError, PayloadEncodeError>),
}

impl<D, E, RS, RD, A, ET, EE, DE, S, R> CommandError<D, E, RS, RD, A, ET, EE, DE, S, R>
where
    S: Terminal<Reason = Infallible>,
{
    /// Removes the space reserved for a terminal state from an open-ended
    /// stream's error. Every possible error keeps its stage and typed cause.
    pub fn without_terminal_state(self) -> CommandError<D, E, RS, RD, A, ET, EE, DE, Infallible, R> {
        match self {
            Self::Admission(error) => CommandError::Admission(error),
            Self::Store(error) => CommandError::Store(error),
            Self::Replay(error) => CommandError::Replay(error),
            Self::Encode(error) => CommandError::Encode(error),
            Self::Decision(DecisionError::Rejected(error)) => CommandError::Decision(DecisionError::Rejected(error)),
            Self::Decision(DecisionError::Evolve(error)) => CommandError::Decision(DecisionError::Evolve(error)),
            Self::Decision(DecisionError::Terminal { reason, .. }) => match reason {},
        }
    }
}

// Delegate decision diagnostics without requiring the domain state to implement Debug.
impl<D, E, RS, RD, A, ET, EE, DE, S, R> std::fmt::Debug for CommandError<D, E, RS, RD, A, ET, EE, DE, S, R>
where
    S: Terminal,
    DecisionError<D, E, S>: std::fmt::Debug,
    StoreError<RS, RD, A>: std::fmt::Debug,
    ReplayError<E, DE, R>: std::fmt::Debug,
    EncodeError<ET, EE>: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Admission(error) => f.debug_tuple("Admission").field(error).finish(),
            Self::Store(error) => f.debug_tuple("Store").field(error).finish(),
            Self::Replay(error) => f.debug_tuple("Replay").field(error).finish(),
            Self::Decision(error) => f.debug_tuple("Decision").field(error).finish(),
            Self::Encode(error) => f.debug_tuple("Encode").field(error).finish(),
        }
    }
}

/// A caller-supplied stream condition that the command cannot satisfy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PreconditionConflictError {
    /// The command declares [`WritePrecondition::NoStream`], so it may only
    /// create a stream, while the caller asserted the stream had already
    /// reached a specific revision.
    ///
    /// Raised before the stream is read: the two assertions are jointly
    /// unsatisfiable whatever the stream turns out to hold.
    #[error("command requires an empty stream but the caller supplied an expected revision")]
    CreateWithRevision,
    /// The command requires an existing stream and the caller requires an empty one.
    #[error("command requires an existing stream but the caller expected an empty stream")]
    ExistingWithEmptyStream,
    /// The caller asserted a revision the stream has never reached.
    #[error("{0}")]
    RevisionAheadOfStream(RevisionAheadOfStream),
}

/// Error detail for a caller-supplied expected revision that exceeds the
/// stream position this execution observed.
///
/// Every store behind this crate serves reads from the stream leader, so a
/// caller's revision is read from the same authority this execution replays
/// from, and stream positions only advance. A caller who read before this
/// execution replayed therefore cannot legitimately hold a revision the
/// replay did not see: such a revision was never assigned to any event.
///
/// It is rejected rather than passed through as
/// [`StreamWritePrecondition::At`] because the append would fail its guard
/// anyway, and it would fail the way ordinary contention does. A caller
/// retrying a fabricated revision would loop on a conflict that no retry can
/// resolve, so naming it here turns a permanent failure back into one.
///
/// A store that served replayed reads from a lagging replica would break the
/// leader-read premise and make this reachable for a correct caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevisionAheadOfStream {
    /// Revision the caller asserted the stream had reached.
    pub expected: StreamPosition,
    /// Stream high-watermark this execution observed, or `None` if the stream
    /// does not exist yet.
    pub observed: Option<StreamPosition>,
}

impl std::fmt::Display for RevisionAheadOfStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.observed {
            Some(observed) => write!(
                f,
                "caller expected revision {} but the stream has only reached {observed}",
                self.expected
            ),
            None => write!(
                f,
                "caller expected revision {} but the stream does not exist",
                self.expected
            ),
        }
    }
}

/// Error detail for a loaded snapshot whose recorded position the stream
/// cannot prove happened, for example after the stream was truncated or
/// replaced without clearing its snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub struct SnapshotAheadOfStreamError {
    /// Position recorded on the loaded snapshot.
    pub snapshot_position: StreamPosition,
    /// Stream high-watermark observed when the snapshot was checked, or
    /// `None` if the stream has no current position.
    pub stream_position: Option<StreamPosition>,
}

impl std::fmt::Display for SnapshotAheadOfStreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.stream_position {
            Some(stream_position) => write!(
                f,
                "snapshot position {} is ahead of current stream position {stream_position}",
                self.snapshot_position
            ),
            None => write!(
                f,
                "snapshot position {} exists but the stream has no current position",
                self.snapshot_position
            ),
        }
    }
}

/// Error detail for a command execution whose stream read returned more
/// events than its configured [`ReplayLimit`] allowed to replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub struct ReplayLimitExceededError {
    /// The replay limit configured for this execution.
    pub limit: ReplayLimit,
    /// The number of stream events the read returned.
    ///
    /// The read is bounded to `limit + 1` events once a [`ReplayLimit`] is
    /// configured, so this is `limit + 1` rather than the stream's true
    /// length whenever the true length is greater than that.
    pub replayed_event_count: u64,
}

impl std::fmt::Display for ReplayLimitExceededError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "command replay read {} events, exceeding the configured limit of {}",
            self.replayed_event_count, self.limit
        )
    }
}

/// A recoverable snapshot failure, kept distinct from [`CommandError`] so a
/// [`SnapshotFailurePolicy`] can inspect the failed operation before deciding
/// whether the command should fail or recover.
#[derive(Debug)]
pub enum SnapshotFailure<'a, ReadSnapshotError, RestoreError = std::convert::Infallible> {
    /// The decoded payload failed the state's invariants.
    InvalidSnapshot(&'a RestoreError),
    /// The loaded snapshot claims a position newer than the stream can prove.
    AheadOfStream(SnapshotAheadOfStreamError),
    /// Reading the snapshot failed, which also covers a snapshot payload that
    /// failed to decode, since the read adapter folds decode failures into
    /// its own error type.
    ReadFailed(&'a ReadSnapshotError),
}

/// Context passed to a [`SnapshotFailurePolicy`] when a snapshot failure occurs.
#[derive(Debug)]
pub struct SnapshotFailureContext<'a, C: Decider, ReadSnapshotError, RestoreError = std::convert::Infallible> {
    /// The command that triggered the failing execution.
    pub command: &'a C,
    /// The failure the policy must decide how to handle.
    pub failure: SnapshotFailure<'a, ReadSnapshotError, RestoreError>,
}

/// The outcome a [`SnapshotFailurePolicy`] chooses for a [`SnapshotFailure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotFailureDecision {
    /// Fail the command with the concrete [`CommandError`] for this failure.
    Fail,
    /// Discard the bad snapshot and replay the command from the beginning of
    /// the stream, as if no snapshot had ever been taken.
    DiscardAndReplay,
}

/// Chooses how a [`DeciderRuntime`] reacts to a snapshot it cannot trust.
///
/// This mirrors [`SnapshotPolicy`]: it lets callers plug in per-command or
/// per-store logic instead of hard-coding one reaction for every decider.
/// [`FailOnSnapshotFailure`] keeps today's behavior of failing the command;
/// [`DiscardAndReplaySnapshotFailure`] discards the bad snapshot and replays
/// from the beginning of the stream. Custom implementations can choose
/// per [`SnapshotFailure`] kind.
pub trait SnapshotFailurePolicy<C: Decider, ReadSnapshotError, RestoreError = std::convert::Infallible> {
    /// Decides how the command execution should react to the given snapshot failure.
    fn decide_snapshot_failure(
        &self,
        context: SnapshotFailureContext<'_, C, ReadSnapshotError, RestoreError>,
    ) -> SnapshotFailureDecision;
}

/// Fails the command on any snapshot failure. This is the default policy and
/// matches the runtime's behavior before [`SnapshotFailurePolicy`] existed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FailOnSnapshotFailure;

impl<C: Decider, ReadSnapshotError, RestoreError> SnapshotFailurePolicy<C, ReadSnapshotError, RestoreError>
    for FailOnSnapshotFailure
{
    fn decide_snapshot_failure(
        &self,
        _context: SnapshotFailureContext<'_, C, ReadSnapshotError, RestoreError>,
    ) -> SnapshotFailureDecision {
        SnapshotFailureDecision::Fail
    }
}

/// Discards a bad snapshot and replays the command from the beginning of the
/// stream instead of failing it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiscardAndReplaySnapshotFailure;

impl<C: Decider, ReadSnapshotError, RestoreError> SnapshotFailurePolicy<C, ReadSnapshotError, RestoreError>
    for DiscardAndReplaySnapshotFailure
{
    fn decide_snapshot_failure(
        &self,
        _context: SnapshotFailureContext<'_, C, ReadSnapshotError, RestoreError>,
    ) -> SnapshotFailureDecision {
        SnapshotFailureDecision::DiscardAndReplay
    }
}

mod sealed;

/// State a command execution resumes from, plus the stream events recorded after it.
pub struct ReplayContext<State> {
    /// State to fold `stream_events` onto: a snapshot's payload, or the decider's initial state.
    state: State,
    /// Position `state` was snapshotted at, or `None` when replay starts from the beginning.
    snapshot_position: Option<StreamPosition>,
    stream_events: Vec<StreamEvent>,
    /// Stream high-watermark observed by the read that produced `stream_events`.
    current_position: Option<StreamPosition>,
    /// The policy can replace the discarded snapshot after a successful append.
    discarded_snapshot: bool,
}

/// The result of loading the initial state and first chunk of history.
pub type LoadReplayResult<State, ReadSnapshotError, ReadStreamError, RestoreError = std::convert::Infallible> =
    Result<ReplayContext<State>, LoadReplayError<ReadSnapshotError, ReadStreamError, RestoreError>>;

/// Why a command execution could not assemble the state and history to replay.
///
/// Widened into the matching [`CommandError`] variants by the skeleton that called it.
#[derive(Debug, thiserror::Error)]
pub enum LoadReplayError<ReadSnapshotError, ReadStreamError, RestoreError = std::convert::Infallible> {
    /// The decoded snapshot could not be restored, and the failure policy chose to fail.
    #[error("invalid command snapshot: {0}")]
    InvalidSnapshot(#[source] RestoreError),
    /// The snapshot store could not be read, and the failure policy chose to fail.
    #[error("{0}")]
    ReadSnapshot(#[source] ReadSnapshotError),
    /// The stream could not be read.
    #[error("{0}")]
    ReadStream(#[source] ReadStreamError),
    /// A snapshot claimed a position the stream cannot prove, and the failure policy chose to fail.
    #[error("{0}")]
    SnapshotAheadOfStream(#[source] SnapshotAheadOfStreamError),
    /// A snapshot's position cannot be advanced to the first event after it.
    #[error("{0}")]
    ReadAfterOverflow(#[source] ReadAfterOverflowError),
}

impl<
    DecideError,
    EvolveError,
    ReadSnapshotError,
    ReadStreamError,
    AppendStreamError,
    EventTypeError,
    PayloadEncodeError,
    DecodeError,
    State: Terminal,
    RestoreError,
> From<LoadReplayError<ReadSnapshotError, ReadStreamError, RestoreError>>
    for CommandError<
        DecideError,
        EvolveError,
        ReadSnapshotError,
        ReadStreamError,
        AppendStreamError,
        EventTypeError,
        PayloadEncodeError,
        DecodeError,
        State,
        RestoreError,
    >
{
    fn from(error: LoadReplayError<ReadSnapshotError, ReadStreamError, RestoreError>) -> Self {
        match error {
            LoadReplayError::InvalidSnapshot(error) => Self::Replay(ReplayError::InvalidSnapshot(error)),
            LoadReplayError::ReadSnapshot(error) => Self::Store(StoreError::ReadSnapshot(error)),
            LoadReplayError::ReadStream(error) => Self::Store(StoreError::ReadStream(error)),
            LoadReplayError::SnapshotAheadOfStream(ahead) => Self::Replay(ReplayError::SnapshotAheadOfStream(ahead)),
            LoadReplayError::ReadAfterOverflow(error) => Self::Replay(ReplayError::ReadAfterOverflow(error)),
        }
    }
}

/// Loads replay state and schedules snapshot writes for the native adapter.
///
/// Only [`Snapshots`] requires a named, cloneable snapshot payload.
/// [`WithoutSnapshots`] can replay a state that does not support snapshots.
pub trait ExecutionSnapshots<C>: sealed::Sealed
where
    C: Decider,
{
    /// The snapshot store's read error, or [`Infallible`] without a store.
    type ReadError;
    /// How a decoded snapshot can fail to produce valid state.
    type RestoreError;

    /// Loads the state to replay onto and the stream events recorded after it.
    ///
    /// Owning the stream read (rather than being handed its result) is what lets a configuration
    /// read from a snapshot position and, when that snapshot turns out to be untrustworthy, read
    /// the stream again from the beginning.
    fn load_replay_context<E>(
        &self,
        event_store: &E,
        command: &C,
        stream_id: &C::StreamId,
        bounds: ReplayBounds,
    ) -> impl Future<
        Output = LoadReplayResult<C::State, Self::ReadError, CommandReadStreamError<E, C>, Self::RestoreError>,
    > + Send
    where
        E: StreamRead<C::StreamId>;

    /// Schedules a snapshot when the policy requests one after a successful append.
    fn store(&self, stream_id: &C::StreamId, context: DecideSnapshot<'_, C>);
}

/// Marks a [`DeciderRuntime`] that has not been configured with a
/// snapshot store, so it always replays from the beginning of the stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WithoutSnapshots;

impl sealed::Sealed for WithoutSnapshots {}

impl<C> ExecutionSnapshots<C> for WithoutSnapshots
where
    C: Decider + Sync,
    C::State: Send,
    C::StreamId: Sync,
{
    type ReadError = std::convert::Infallible;
    type RestoreError = std::convert::Infallible;

    async fn load_replay_context<E>(
        &self,
        event_store: &E,
        _command: &C,
        stream_id: &C::StreamId,
        bounds: ReplayBounds,
    ) -> LoadReplayResult<C::State, Self::ReadError, CommandReadStreamError<E, C>, Self::RestoreError>
    where
        E: StreamRead<C::StreamId>,
    {
        let stream_read = read_stream_for_execution(
            event_store,
            ReadStreamRequest {
                stream_id,
                from: ReadFrom::Beginning,
            },
            bounds.read_bound(0),
        )
        .await
        .map_err(LoadReplayError::ReadStream)?;

        Ok(ReplayContext {
            state: C::State::default(),
            snapshot_position: None,
            current_position: stream_read.current_position,
            stream_events: stream_read.events,
            discarded_snapshot: false,
        })
    }

    fn store(&self, _stream_id: &C::StreamId, _context: DecideSnapshot<'_, C>) {}
}

/// Marks a [`Snapshots`] configuration that has not been given a
/// [`SnapshotTaskScheduler`], so snapshot writes are not scheduled at all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WithoutSnapshotTaskScheduler;

/// Snapshot store, policy, task scheduler, and failure policy configured for
/// a [`DeciderRuntime`].
pub struct Snapshots<'a, S, P, Spawn = WithoutSnapshotTaskScheduler, F = FailOnSnapshotFailure> {
    snapshot_store: &'a S,
    policy: P,
    schedule_snapshot_task: Spawn,
    failure_policy: F,
}

impl<'a, S, P> Snapshots<'a, S, P, WithoutSnapshotTaskScheduler, FailOnSnapshotFailure> {
    /// Configures a snapshot store and policy with no task scheduler and the
    /// default [`FailOnSnapshotFailure`] failure policy.
    pub fn new(snapshot_store: &'a S, policy: P) -> Self {
        Self {
            snapshot_store,
            policy,
            schedule_snapshot_task: WithoutSnapshotTaskScheduler,
            failure_policy: FailOnSnapshotFailure,
        }
    }
}

impl<'a, S, P, Spawn, F> Snapshots<'a, S, P, Spawn, F> {
    fn schedule_snapshot_tasks_with<NextSpawn>(
        self,
        schedule_snapshot_task: NextSpawn,
    ) -> Snapshots<'a, S, P, NextSpawn, F> {
        Snapshots {
            snapshot_store: self.snapshot_store,
            policy: self.policy,
            schedule_snapshot_task,
            failure_policy: self.failure_policy,
        }
    }

    fn with_snapshot_failure_policy<NextF>(self, failure_policy: NextF) -> Snapshots<'a, S, P, Spawn, NextF> {
        Snapshots {
            snapshot_store: self.snapshot_store,
            policy: self.policy,
            schedule_snapshot_task: self.schedule_snapshot_task,
            failure_policy,
        }
    }
}

impl<S, P, Spawn, F> sealed::Sealed for Snapshots<'_, S, P, Spawn, F> {}

impl<C, S, P, Spawn, F> ExecutionSnapshots<C> for Snapshots<'_, S, P, Spawn, F>
where
    C: Decider + Sync,
    C::State: StateSnapshot + Send + 'static,
    SnapshotRestoreError<C::State>: std::error::Error + Send + Sync + 'static,
    <C::State as StateSnapshot>::Payload: Clone + SnapshotType + Send + 'static,
    C::StreamId: std::fmt::Display + Sync + ToOwned,
    <C::StreamId as ToOwned>::Owned: Borrow<C::StreamId> + Send + 'static,
    S: Clone
        + SnapshotRead<<C::State as StateSnapshot>::Payload, C::StreamId>
        + SnapshotWrite<<C::State as StateSnapshot>::Payload, C::StreamId>
        + 'static,
    P: SnapshotPolicy<C> + Sync,
    Spawn: SnapshotTaskScheduler + Send + Sync,
    F: SnapshotFailurePolicy<C, CommandReadSnapshotError<S, C>, SnapshotRestoreError<C::State>> + Sync,
{
    type ReadError = CommandReadSnapshotError<S, C>;
    type RestoreError = SnapshotRestoreError<C::State>;

    async fn load_replay_context<E>(
        &self,
        event_store: &E,
        command: &C,
        stream_id: &C::StreamId,
        bounds: ReplayBounds,
    ) -> LoadReplayResult<C::State, Self::ReadError, CommandReadStreamError<E, C>, Self::RestoreError>
    where
        E: StreamRead<C::StreamId>,
    {
        let read_snapshot_span = tracing::info_span!(
            span::DECIDER_READ_SNAPSHOT,
            stream_id = %stream_id,
            snapshot_outcome = tracing::field::Empty,
        );

        let mut discarded_snapshot = false;
        let (mut snapshot_position, mut state, mut snapshot_outcome) = match self
            .snapshot_store
            .read_snapshot(ReadSnapshotRequest { snapshot_id: stream_id })
            .instrument(read_snapshot_span.clone())
            .await
        {
            Ok(response) => match response.snapshot {
                None => (None, C::State::default(), attribute::SnapshotOutcome::Miss),
                Some(snapshot) => match C::State::try_from(snapshot.payload) {
                    Ok(state) => (Some(snapshot.position), state, attribute::SnapshotOutcome::Hit),
                    Err(error) => {
                        let decision = self.failure_policy.decide_snapshot_failure(SnapshotFailureContext {
                            command,
                            failure: SnapshotFailure::InvalidSnapshot(&error),
                        });
                        if decision == SnapshotFailureDecision::Fail {
                            record_snapshot_read_outcome(&read_snapshot_span, attribute::SnapshotOutcome::Failed);
                            return Err(LoadReplayError::InvalidSnapshot(error));
                        }
                        discarded_snapshot = true;
                        (
                            None,
                            C::State::default(),
                            attribute::SnapshotOutcome::DiscardedReadFailure,
                        )
                    }
                },
            },
            Err(error) => {
                let decision = self.failure_policy.decide_snapshot_failure(SnapshotFailureContext {
                    command,
                    failure: SnapshotFailure::ReadFailed(&error),
                });
                match decision {
                    SnapshotFailureDecision::Fail => {
                        record_snapshot_read_outcome(&read_snapshot_span, attribute::SnapshotOutcome::Failed);
                        return Err(LoadReplayError::ReadSnapshot(error));
                    }
                    SnapshotFailureDecision::DiscardAndReplay => {
                        discarded_snapshot = true;
                        (
                            None,
                            C::State::default(),
                            attribute::SnapshotOutcome::DiscardedReadFailure,
                        )
                    }
                }
            }
        };

        let from = match snapshot_position {
            Some(position) => ReadFrom::after(position).map_err(LoadReplayError::ReadAfterOverflow)?,
            None => ReadFrom::Beginning,
        };
        let stream_read =
            read_stream_for_execution(event_store, ReadStreamRequest { stream_id, from }, bounds.read_bound(0))
                .await
                .map_err(LoadReplayError::ReadStream)?;
        let mut current_position = stream_read.current_position;
        let mut stream_events = stream_read.events;

        if let Some(position) = snapshot_position
            && let Err(ahead_of_stream) = ensure_snapshot_not_ahead(position, current_position)
        {
            let decision = self.failure_policy.decide_snapshot_failure(SnapshotFailureContext {
                command,
                failure: SnapshotFailure::AheadOfStream(ahead_of_stream),
            });
            match decision {
                SnapshotFailureDecision::Fail => {
                    record_snapshot_read_outcome(&read_snapshot_span, attribute::SnapshotOutcome::Failed);
                    return Err(LoadReplayError::SnapshotAheadOfStream(ahead_of_stream));
                }
                SnapshotFailureDecision::DiscardAndReplay => {
                    discarded_snapshot = true;
                    snapshot_position = None;
                    state = C::State::default();
                    snapshot_outcome = attribute::SnapshotOutcome::DiscardedAheadOfStream;

                    let replay = read_stream_for_execution(
                        event_store,
                        ReadStreamRequest {
                            stream_id,
                            from: ReadFrom::Beginning,
                        },
                        bounds.read_bound(0),
                    )
                    .await
                    .map_err(LoadReplayError::ReadStream)?;
                    current_position = replay.current_position;
                    stream_events = replay.events;
                }
            }
        }

        record_snapshot_read_outcome(&read_snapshot_span, snapshot_outcome);

        Ok(ReplayContext {
            state,
            snapshot_position,
            stream_events,
            current_position,
            discarded_snapshot,
        })
    }

    fn store(&self, stream_id: &C::StreamId, context: DecideSnapshot<'_, C>) {
        let position = context.stream_position;
        let state = context.state;
        if self.policy.decide_snapshot(context) == SnapshotDecision::Take {
            schedule_snapshot_write(
                &self.schedule_snapshot_task,
                self.snapshot_store,
                stream_id,
                Snapshot::new(position, state.as_ref().clone()),
            );
        }
    }
}

/// Runs typed Rust commands using the native Decider engine.
#[derive(Debug, Default, Clone, Copy)]
pub struct Native;

#[doc(hidden)]
pub struct NativeDecision<C: Decider> {
    state: C::State,
    terminal_reason: Option<<C::State as Terminal>::Reason>,
    events: Events<C::Event>,
    discarded_snapshot: bool,
    snapshot_position: Option<StreamPosition>,
    replayed_event_count: u64,
}

impl<E, C, S, G> ExecutionAdapter<E, C, S, G> for Native
where
    C: Decider + Sync,
    C::Event: EventType + EventIdentity + EventEncode + EventDecode,
    C::StreamId: std::fmt::Display + Sync,
    E: StreamRead<C::StreamId> + StreamAppend<C::StreamId>,
    S: ExecutionSnapshots<C> + Sync,
    G: NowV7 + Sync,
    C::State: Send,
    CommandEventTypeError<C>: std::error::Error + Send + Sync + 'static,
    CommandEventPayloadEncodeError<C>: std::error::Error + Send + Sync + 'static,
    CommandEventDecodeError<C>: std::error::Error + Send + Sync + 'static,
{
    type StreamId = C::StreamId;
    type Pending = NativeDecision<C>;
    type Success = CommandSuccess<C::State, C::Event>;
    type Error = NativeError<C, E, S>;

    fn write_precondition(&self, _: &C) -> WritePrecondition {
        C::WRITE_PRECONDITION
    }

    fn failure_outcome(error: &Self::Error) -> attribute::DecisionOutcome {
        decision_outcome_for_error(error)
    }

    fn append_error(error: CommandAppendStreamError<E, C>) -> Self::Error {
        StoreError::Append(error).into()
    }

    async fn prepare(
        &self,
        context: &Attempt<'_, E, C, S, G>,
        observed: &mut Option<StreamPosition>,
    ) -> Result<Prepared<impl Borrow<Self::StreamId> + Send, Self::Pending>, Self::Error> {
        let stream_id = context.command.stream_id();
        tracing::Span::current().record(attribute::STREAM_ID, tracing::field::display(stream_id));
        let precondition = context.declared;
        // A command that may only create its stream has no history to load: any history at all
        // would already violate the precondition the append is about to be guarded on. Skipping
        // both reads keeps creation a single round trip.
        let ReplayContext {
            state,
            snapshot_position,
            stream_events,
            current_position,
            discarded_snapshot,
        } = if precondition == WritePrecondition::NoStream {
            ReplayContext {
                state: C::State::default(),
                snapshot_position: None,
                stream_events: Vec::new(),
                current_position: None,
                discarded_snapshot: false,
            }
        } else {
            context
                .snapshots
                .load_replay_context(context.store, context.command, stream_id, context.bounds)
                .await?
        };

        *observed = current_position;
        let mut cursor = ReplayCursor::new(context.bounds, current_position);
        let mut state = state;
        let mut chunk = stream_events;
        loop {
            cursor.truncate_to_tail(&mut chunk);
            let replayed_event_count = cursor.advance(&chunk);
            ensure_replay_within_limit(context.bounds.limit(), replayed_event_count)
                .map_err(ReplayError::LimitExceeded)?;
            state = evolve_state_from_stream_events::<C, S::RestoreError>(state, chunk)?;

            let Some(next_read) = cursor.next_read() else {
                break;
            };
            let from = next_read.map_err(ReplayError::ReadAfterOverflow)?;
            chunk = read_stream_for_execution(
                context.store,
                ReadStreamRequest { stream_id, from },
                cursor.read_bound(),
            )
            .await
            .map_err(StoreError::ReadStream)?
            .events;
            if chunk.is_empty() {
                break;
            }
        }

        let replayed_event_count = cursor.replayed_event_count();
        metrics().replay_events.add(replayed_event_count, &[]);

        let stream_write_precondition = context.resolve_precondition(current_position)?;
        let (state, events) = evaluate_decision(state, context.command)?;
        let terminal_reason = terminal_reason(&state);
        let mut encoded_events = Vec::with_capacity(events.len());
        for (index, event) in events.iter().enumerate() {
            let id = event.event_id().unwrap_or_else(|| match context.command_id {
                Some(command_id) => command_id.event_id(index),
                None => EventId::new(context.generator.now_v7()),
            });
            encoded_events.push(Event {
                id,
                r#type: event.event_type().map_err(EncodeError::EventType)?.to_string(),
                content: event.encode().map_err(EncodeError::Payload)?,
                headers: context.headers.clone(),
            });
        }

        Ok(Prepared {
            stream: stream_id,
            precondition: stream_write_precondition,
            events: encoded_events,
            pending: NativeDecision {
                state,
                terminal_reason,
                events,
                discarded_snapshot,
                snapshot_position,
                replayed_event_count,
            },
        })
    }

    fn committed(
        &self,
        context: &Attempt<'_, E, C, S, G>,
        stream_id: &C::StreamId,
        pending: Self::Pending,
        stream_position: StreamPosition,
    ) -> Self::Success {
        let NativeDecision {
            state,
            terminal_reason,
            events,
            discarded_snapshot,
            snapshot_position,
            replayed_event_count,
        } = pending;
        context.snapshots.store(
            stream_id,
            DecideSnapshot {
                discarded_snapshot,
                command: context.command,
                stream_position,
                snapshot_position,
                state: &state,
                events: &events,
                replayed_event_count,
            },
        );
        CommandSuccess {
            stream_position,
            terminal_reason,
            events,
            state,
        }
    }
}

/// Rejects a command whose stream read returned more events than its
/// [`ReplayLimit`] allows to replay, before any of them are folded.
pub fn ensure_replay_within_limit(
    replay_limit: Option<ReplayLimit>,
    replayed_event_count: u64,
) -> Result<(), ReplayLimitExceededError> {
    match replay_limit {
        Some(limit) if replayed_event_count > limit.as_u64() => Err(ReplayLimitExceededError {
            limit,
            replayed_event_count,
        }),
        _ => Ok(()),
    }
}

/// Reads a stream for a command execution, bounding the read to one more
/// than the configured [`ReplayLimit`] when one is set.
///
/// Capping the fetched count at `limit + 1` is enough to detect that the
/// limit was exceeded without reading the rest of the stream: a response
/// with `limit + 1` events proves the true count is more than the limit,
/// which is exactly what [`ensure_replay_within_limit`] needs to reject the
/// command. With no configured limit, this reads the stream unbounded, same
/// as before.
pub async fn read_stream_for_execution<StreamId, E>(
    event_store: &E,
    request: ReadStreamRequest<'_, StreamId>,
    read_bound: Option<u64>,
) -> Result<ReadStreamResponse, E::Error>
where
    StreamId: ?Sized,
    E: StreamRead<StreamId>,
{
    match read_bound {
        Some(max_events) => event_store.read_stream_bounded(request, max_events).await,
        None => event_store.read_stream(request).await,
    }
}

/// Rejects a snapshot claiming a position the stream has not reached, which
/// means the snapshot cannot be trusted to summarize the events before it.
pub fn ensure_snapshot_not_ahead(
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

fn schedule_snapshot_write<S, Payload, StreamId, Spawn>(
    schedule_snapshot_task: &Spawn,
    snapshot_store: &S,
    stream_id: &StreamId,
    snapshot: Snapshot<Payload>,
) where
    S: SnapshotWrite<Payload, StreamId> + Clone + Send + Sync + 'static,
    S::Error: std::fmt::Display + Send + 'static,
    Payload: SnapshotType + Send + 'static,
    StreamId: std::fmt::Display + ToOwned + ?Sized,
    StreamId::Owned: Borrow<StreamId> + Send + 'static,
    Spawn: SnapshotTaskScheduler + Send + Sync,
{
    let snapshot_store = snapshot_store.clone();
    let stream_id_for_log = stream_id.to_string();
    let stream_id = stream_id.to_owned();

    schedule_snapshot_task.schedule(async move {
        let span = tracing::info_span!(
            span::DECIDER_WRITE_SNAPSHOT,
            stream_id = %stream_id_for_log,
            snapshot_write_success = tracing::field::Empty,
        );
        let result = snapshot_store
            .write_snapshot(WriteSnapshotRequest {
                snapshot_id: stream_id.borrow(),
                snapshot,
            })
            .instrument(span.clone())
            .await;
        let success = result.is_ok();
        span.record(attribute::SNAPSHOT_WRITE_SUCCESS, success);
        metrics()
            .snapshot_writes
            .add(1, &[KeyValue::new(attribute::SNAPSHOT_WRITE_SUCCESS, success)]);
        if let Err(source) = result {
            tracing::warn!(stream_id = %stream_id_for_log, error = %source, "failed to write snapshot");
        }
    });
}

#[allow(
    clippy::disallowed_methods,
    reason = "decider runtime replay path; the disallowed_methods rule targets test code calling decide/evolve directly"
)]
fn evolve_state_from_stream_events<C, RestoreError>(
    mut state: C::State,
    stream_events: Vec<StreamEvent>,
) -> Result<C::State, ReplayError<EvolveError<C>, CommandEventDecodeError<C>, RestoreError>>
where
    C: Decider,
    C::Event: EventDecode,
    CommandEventDecodeError<C>: std::error::Error + Send + Sync + 'static,
{
    for stream_event in stream_events {
        // Foreign envelopes still advance the stream position.
        if let Some(event) = stream_event.decode::<C::Event>().map_err(ReplayError::Decode)? {
            state = state.evolve(&event).map_err(ReplayError::Evolve)?;
        }
    }

    Ok(state)
}

#[cfg(test)]
mod tests;
