//! Typed operational events for engine observability.
//!
//! Events carry bounded dimensions only. They never carry promise or task
//! identifiers, origin names, function names, or payloads. The default
//! observer writes them through `tracing`; custom observers are isolated from
//! the request path by a bounded queue and a dedicated worker thread.

use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread;

/// Stable target used by the default `tracing` observer.
pub const EVENTS_TARGET: &str = "durable_nats::operational_events";

/// Default number of events buffered for observers.
pub const DEFAULT_QUEUE_CAPACITY: usize = 1024;

/// The transport that admitted a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transport {
    Nats,
    ConnectRpc,
    InProcess,
}

impl Transport {
    pub const fn as_str(self) -> &'static str {
        match self {
            Transport::Nats => "nats",
            Transport::ConnectRpc => "connect_rpc",
            Transport::InProcess => "in_process",
        }
    }
}

/// Why an acquired task stopped being owned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwnershipLossReason {
    LeaseExpired,
    ExecutionLimitReached,
}

impl OwnershipLossReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            OwnershipLossReason::LeaseExpired => "lease_expired",
            OwnershipLossReason::ExecutionLimitReached => "execution_limit_reached",
        }
    }
}

/// The terminal settlement carried by a task or promise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettlementOutcome {
    Resolved,
    Rejected,
    RejectedCanceled,
    RejectedTimedOut,
    Unknown,
}

impl SettlementOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            SettlementOutcome::Resolved => "resolved",
            SettlementOutcome::Rejected => "rejected",
            SettlementOutcome::RejectedCanceled => "rejected_canceled",
            SettlementOutcome::RejectedTimedOut => "rejected_timedout",
            SettlementOutcome::Unknown => "unknown",
        }
    }

    pub fn from_state(state: &str) -> Self {
        match state {
            "resolved" => SettlementOutcome::Resolved,
            "rejected" => SettlementOutcome::Rejected,
            "rejected_canceled" => SettlementOutcome::RejectedCanceled,
            "rejected_timedout" => SettlementOutcome::RejectedTimedOut,
            _ => SettlementOutcome::Unknown,
        }
    }
}

/// The timer that fired after its deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimerKind {
    TaskLease,
    TaskRetry,
    PromiseTimeout,
    Schedule,
}

impl TimerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            TimerKind::TaskLease => "task_lease",
            TimerKind::TaskRetry => "task_retry",
            TimerKind::PromiseTimeout => "promise_timeout",
            TimerKind::Schedule => "schedule",
        }
    }
}

/// The recovery mechanism a pass belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecoveryPassKind {
    Outbox,
    TimerReconciliation,
}

impl RecoveryPassKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            RecoveryPassKind::Outbox => "outbox",
            RecoveryPassKind::TimerReconciliation => "timer_reconciliation",
        }
    }
}

/// A typed operational event.
///
/// Each variant has a stable snake_case name and a documented unit. Fields are
/// bounded dimensions or numeric measurements; no variant accepts free-form
/// identifiers or payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationalEvent {
    /// A handler admission completed. Unit: count.
    TaskAcquired { transport: Transport },
    /// An acquired task returned to the runnable state. Unit: count.
    TaskOwnershipLost { reason: OwnershipLossReason },
    /// A task reached its terminal state. Unit: count.
    TaskSettled { outcome: SettlementOutcome },
    /// A promise reached a terminal state. Unit: count.
    PromiseSettled { outcome: SettlementOutcome },
    /// A timer was observed after its deadline. Unit: milliseconds.
    TimerFiredLate { timer: TimerKind, lateness_ms: u64 },
    /// A recovery pass began. Unit: count.
    RecoveryPassStarted { kind: RecoveryPassKind },
    /// A recovery pass finished. Unit: milliseconds for `duration_ms`; the
    /// item fields are counts.
    RecoveryPassFinished {
        kind: RecoveryPassKind,
        items_examined: u64,
        items_repaired: u64,
        duration_ms: u64,
    },
    /// Pending tasks observed while processing one origin. Unit: count.
    QueueProgress { pending_tasks: u64 },
}

impl OperationalEvent {
    /// Stable snake_case event name.
    pub const fn name(&self) -> &'static str {
        match self {
            OperationalEvent::TaskAcquired { .. } => "task_acquired",
            OperationalEvent::TaskOwnershipLost { .. } => "task_ownership_lost",
            OperationalEvent::TaskSettled { .. } => "task_settled",
            OperationalEvent::PromiseSettled { .. } => "promise_settled",
            OperationalEvent::TimerFiredLate { .. } => "timer_fired_late",
            OperationalEvent::RecoveryPassStarted { .. } => "recovery_pass_started",
            OperationalEvent::RecoveryPassFinished { .. } => "recovery_pass_finished",
            OperationalEvent::QueueProgress { .. } => "queue_progress",
        }
    }

    /// Documented unit for the event's primary measurement.
    pub const fn unit(&self) -> &'static str {
        match self {
            OperationalEvent::TimerFiredLate { .. }
            | OperationalEvent::RecoveryPassFinished { .. } => "ms",
            _ => "count",
        }
    }

    /// Stable field names and values for this event.
    pub fn fields(&self) -> Vec<(&'static str, String)> {
        match self {
            OperationalEvent::TaskAcquired { transport } => {
                vec![("transport", transport.as_str().to_owned())]
            }
            OperationalEvent::TaskOwnershipLost { reason } => {
                vec![("reason", reason.as_str().to_owned())]
            }
            OperationalEvent::TaskSettled { outcome } => {
                vec![("outcome", outcome.as_str().to_owned())]
            }
            OperationalEvent::PromiseSettled { outcome } => {
                vec![("outcome", outcome.as_str().to_owned())]
            }
            OperationalEvent::TimerFiredLate { timer, lateness_ms } => vec![
                ("timer", timer.as_str().to_owned()),
                ("lateness_ms", lateness_ms.to_string()),
            ],
            OperationalEvent::RecoveryPassStarted { kind } => {
                vec![("kind", kind.as_str().to_owned())]
            }
            OperationalEvent::RecoveryPassFinished {
                kind,
                items_examined,
                items_repaired,
                duration_ms,
            } => vec![
                ("kind", kind.as_str().to_owned()),
                ("items_examined", items_examined.to_string()),
                ("items_repaired", items_repaired.to_string()),
                ("duration_ms", duration_ms.to_string()),
            ],
            OperationalEvent::QueueProgress { pending_tasks } => {
                vec![("pending_tasks", pending_tasks.to_string())]
            }
        }
    }

    /// Renders the stable name, unit, and fields without any identifiers.
    pub fn render(&self) -> String {
        let mut parts = vec![
            format!("event={}", self.name()),
            format!("unit={}", self.unit()),
        ];
        parts.extend(
            self.fields()
                .into_iter()
                .map(|(name, value)| format!("{name}={value}")),
        );
        parts.join(" ")
    }
}

/// Receives operational events on the dispatcher's worker thread.
pub trait EventObserver: Send + Sync {
    fn on_event(&self, event: &OperationalEvent);
}

/// Alias that makes the observer's purpose explicit at call sites.
pub use EventObserver as OperationalEventObserver;

/// The default observer: one `tracing` event per operational event, under one
/// stable target with stable field names.
///
/// Events are written at `debug`. Every request emits at least one event, so
/// writing them at `info` would add a log line per request to a server
/// running with its default level.
#[derive(Debug, Default, Clone, Copy)]
pub struct TracingObserver;

impl EventObserver for TracingObserver {
    fn on_event(&self, event: &OperationalEvent) {
        match *event {
            OperationalEvent::TaskAcquired { transport } => {
                tracing::debug!(
                    target: EVENTS_TARGET,
                    event = event.name(),
                    unit = event.unit(),
                    transport = transport.as_str(),
                );
            }
            OperationalEvent::TaskOwnershipLost { reason } => {
                tracing::debug!(
                    target: EVENTS_TARGET,
                    event = event.name(),
                    unit = event.unit(),
                    reason = reason.as_str(),
                );
            }
            OperationalEvent::TaskSettled { outcome } => {
                tracing::debug!(
                    target: EVENTS_TARGET,
                    event = event.name(),
                    unit = event.unit(),
                    outcome = outcome.as_str(),
                );
            }
            OperationalEvent::PromiseSettled { outcome } => {
                tracing::debug!(
                    target: EVENTS_TARGET,
                    event = event.name(),
                    unit = event.unit(),
                    outcome = outcome.as_str(),
                );
            }
            OperationalEvent::TimerFiredLate { timer, lateness_ms } => {
                tracing::debug!(
                    target: EVENTS_TARGET,
                    event = event.name(),
                    unit = event.unit(),
                    timer = timer.as_str(),
                    lateness_ms,
                );
            }
            OperationalEvent::RecoveryPassStarted { kind } => {
                tracing::debug!(
                    target: EVENTS_TARGET,
                    event = event.name(),
                    unit = event.unit(),
                    kind = kind.as_str(),
                );
            }
            OperationalEvent::RecoveryPassFinished {
                kind,
                items_examined,
                items_repaired,
                duration_ms,
            } => {
                tracing::debug!(
                    target: EVENTS_TARGET,
                    event = event.name(),
                    unit = event.unit(),
                    kind = kind.as_str(),
                    items_examined,
                    items_repaired,
                    duration_ms,
                );
            }
            OperationalEvent::QueueProgress { pending_tasks } => {
                tracing::debug!(
                    target: EVENTS_TARGET,
                    event = event.name(),
                    unit = event.unit(),
                    pending_tasks,
                );
            }
        }
    }
}

/// Counters for events the dispatcher could not deliver.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventStats {
    /// Events dropped because the bounded queue was full or unavailable.
    pub dropped: u64,
    /// Observer calls that panicked.
    pub panicked: u64,
}

struct DispatcherInner {
    sender: SyncSender<OperationalEvent>,
    dropped: AtomicU64,
    panicked: Arc<AtomicU64>,
    observer_count: usize,
    accepting: bool,
}

/// Bounded, panic-isolating dispatcher for operational events.
///
/// `emit` never waits for observers. A full queue drops the event and
/// increments the drop counter. Observer panics are caught on the worker
/// thread and increment the panic counter.
#[derive(Clone)]
pub struct EventDispatcher {
    inner: Arc<DispatcherInner>,
}

impl EventDispatcher {
    /// Creates a dispatcher with the default queue capacity.
    pub fn new(observers: Vec<Arc<dyn EventObserver>>) -> Self {
        Self::with_capacity(observers, DEFAULT_QUEUE_CAPACITY)
    }

    /// Creates a dispatcher with a specific bounded queue capacity.
    pub fn with_capacity(observers: Vec<Arc<dyn EventObserver>>, capacity: usize) -> Self {
        let capacity = capacity.max(1);
        let (sender, receiver) = sync_channel(capacity);
        let panicked = Arc::new(AtomicU64::new(0));
        let worker_panicked = Arc::clone(&panicked);
        let observer_count = observers.len();
        let worker = thread::Builder::new()
            .name("durable-nats-events".to_owned())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    for observer in &observers {
                        let result = catch_unwind(AssertUnwindSafe(|| observer.on_event(&event)));
                        if result.is_err() {
                            worker_panicked.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            });
        let accepting = worker.is_ok();
        Self {
            inner: Arc::new(DispatcherInner {
                sender,
                dropped: AtomicU64::new(0),
                panicked,
                observer_count,
                accepting,
            }),
        }
    }

    /// Creates a dispatcher backed by the default `tracing` observer.
    pub fn with_default_observer() -> Self {
        Self::new(vec![Arc::new(TracingObserver)])
    }

    /// Enqueues without blocking. Drops and counts when the queue is full.
    pub fn emit(&self, event: OperationalEvent) {
        if self.inner.observer_count == 0 {
            return;
        }
        if !self.inner.accepting {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.inner.sender.try_send(event).is_err() {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Reads the drop and panic counters.
    pub fn stats(&self) -> EventStats {
        EventStats {
            dropped: self.inner.dropped.load(Ordering::Relaxed),
            panicked: self.inner.panicked.load(Ordering::Relaxed),
        }
    }

    pub fn dropped(&self) -> u64 {
        self.stats().dropped
    }

    pub fn panicked(&self) -> u64 {
        self.stats().panicked
    }

    pub fn observer_count(&self) -> usize {
        self.inner.observer_count
    }
}

fn global_dispatcher() -> &'static RwLock<EventDispatcher> {
    static GLOBAL: OnceLock<RwLock<EventDispatcher>> = OnceLock::new();
    GLOBAL.get_or_init(|| RwLock::new(EventDispatcher::with_default_observer()))
}

/// Returns a clone of the process-wide dispatcher.
pub fn dispatcher() -> EventDispatcher {
    global_dispatcher()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Replaces the process-wide dispatcher.
pub fn set_dispatcher(dispatcher: EventDispatcher) {
    *global_dispatcher()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = dispatcher;
}

/// Restores the default `tracing` observer.
pub fn reset_dispatcher() {
    set_dispatcher(EventDispatcher::with_default_observer());
}

thread_local! {
    static CAPTURE: std::cell::RefCell<Option<Vec<OperationalEvent>>> =
        const { std::cell::RefCell::new(None) };
    static CURRENT_TRANSPORT: Cell<Transport> = const { Cell::new(Transport::InProcess) };
}

/// Starts collecting events for one state-machine attempt. The caller must
/// finish with [`end_capture`] before any await point.
pub(crate) fn begin_capture() {
    CAPTURE.with(|capture| {
        *capture.borrow_mut() = Some(Vec::new());
    });
}

/// Takes the events collected for one state-machine attempt.
pub(crate) fn end_capture() -> Vec<OperationalEvent> {
    CAPTURE.with(|capture| capture.borrow_mut().take().unwrap_or_default())
}

/// Emits to the active capture, or directly when no capture is active.
pub fn emit(event: OperationalEvent) {
    let mut pending = Some(event);
    let captured = CAPTURE.with(|capture| {
        let mut capture = capture.borrow_mut();
        match capture.as_mut() {
            Some(events) => {
                events.push(pending.take().expect("event is present"));
                true
            }
            None => false,
        }
    });
    if !captured {
        dispatcher().emit(pending.take().expect("event is present"));
    }
}

pub(crate) fn emit_all(events: Vec<OperationalEvent>) {
    for event in events {
        emit(event);
    }
}

/// Returns the transport assigned to the current synchronous dispatch.
pub fn current_transport() -> Transport {
    CURRENT_TRANSPORT.with(Cell::get)
}

/// Scopes the transport for the current synchronous dispatch.
pub(crate) struct TransportGuard {
    previous: Transport,
}

impl TransportGuard {
    pub(crate) fn new(transport: Transport) -> Self {
        let previous = CURRENT_TRANSPORT.with(|current| current.replace(transport));
        Self { previous }
    }
}

impl Drop for TransportGuard {
    fn drop(&mut self) {
        CURRENT_TRANSPORT.with(|current| current.set(self.previous));
    }
}
