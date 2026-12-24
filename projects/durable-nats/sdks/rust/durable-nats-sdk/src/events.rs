//! Typed operational events for worker observability.
//!
//! Events carry bounded dimensions only. They never carry promise or task
//! identifiers, origin names, function names, or payloads. Applications
//! register one observer through [`crate::worker::Worker`] or
//! [`crate::client::Client`]. Observers run on a dedicated thread behind a
//! bounded queue and cannot participate in workflow execution.

use std::collections::{HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use tokio::time::Instant;

use crate::__test_resource_counters as counters;

/// Default number of events buffered for the observer.
pub const DEFAULT_OBSERVER_QUEUE_CAPACITY: usize = 1024;

/// Maximum number of suspension records retained by one worker.
pub const SUSPENSION_TRACKING_CAPACITY: usize = 1024;

/// How long worker shutdown waits for observer code.
///
/// The worker never waits for an observer. Queued events are discarded during
/// shutdown and the observer thread is detached.
pub const OBSERVER_SHUTDOWN_BOUND: Duration = Duration::ZERO;

const OWNERSHIP_DEDUP_CAPACITY: usize = 1024;

/// The terminal state of one admitted handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HandlerOutcome {
    Completed,
    Failed,
    Suspended,
    Released,
    LostOwnership,
    Abandoned,
}

impl HandlerOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            HandlerOutcome::Completed => "completed",
            HandlerOutcome::Failed => "failed",
            HandlerOutcome::Suspended => "suspended",
            HandlerOutcome::Released => "released",
            HandlerOutcome::LostOwnership => "lost_ownership",
            HandlerOutcome::Abandoned => "abandoned",
        }
    }
}

/// Why a worker stopped owning a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OwnershipLossReason {
    /// A task-scoped request observed a fencing conflict.
    LeaseConflict,
}

impl OwnershipLossReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            OwnershipLossReason::LeaseConflict => "lease_conflict",
        }
    }
}

/// A typed worker operational event.
///
/// Each variant has a stable snake_case name and a documented unit. Fields are
/// bounded dimensions or numeric measurements; no variant accepts free-form
/// identifiers or payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkerOperationalEvent {
    /// A handler admission completed after `task.acquire` succeeded.
    /// Unit: count.
    HandlerAdmitted,
    /// An admitted handler ended. Unit: count.
    HandlerFinished { outcome: HandlerOutcome },
    /// Recorded journal steps were answered from the journal. Unit: count.
    ReplayPerformed { replayed_steps: u64, matched: bool },
    /// Time from a successful suspension to the acquire that continued it in
    /// this worker process. Unit: milliseconds.
    WaitLatency { wait_ms: u64 },
    /// A heartbeat or task mutation observed a fencing conflict. Unit: count.
    OwnershipLost { reason: OwnershipLossReason },
}

impl WorkerOperationalEvent {
    /// Stable snake_case event name.
    pub const fn name(&self) -> &'static str {
        match self {
            WorkerOperationalEvent::HandlerAdmitted => "handler_admitted",
            WorkerOperationalEvent::HandlerFinished { .. } => "handler_finished",
            WorkerOperationalEvent::ReplayPerformed { .. } => "replay_performed",
            WorkerOperationalEvent::WaitLatency { .. } => "wait_latency",
            WorkerOperationalEvent::OwnershipLost { .. } => "ownership_lost",
        }
    }

    /// Documented unit for the event's primary measurement.
    pub const fn unit(&self) -> &'static str {
        match self {
            WorkerOperationalEvent::WaitLatency { .. } => "ms",
            _ => "count",
        }
    }

    /// Stable field names and values for this event.
    pub fn fields(&self) -> Vec<(&'static str, String)> {
        match self {
            WorkerOperationalEvent::HandlerAdmitted => Vec::new(),
            WorkerOperationalEvent::HandlerFinished { outcome } => {
                vec![("outcome", outcome.as_str().to_owned())]
            }
            WorkerOperationalEvent::ReplayPerformed {
                replayed_steps,
                matched,
            } => vec![
                ("replayed_steps", replayed_steps.to_string()),
                ("matched", matched.to_string()),
            ],
            WorkerOperationalEvent::WaitLatency { wait_ms } => {
                vec![("wait_ms", wait_ms.to_string())]
            }
            WorkerOperationalEvent::OwnershipLost { reason } => {
                vec![("reason", reason.as_str().to_owned())]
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

/// Receives worker operational events on the dispatcher thread.
pub trait WorkerEventObserver: Send + Sync {
    fn on_event(&self, event: &WorkerOperationalEvent);
}

impl<F> WorkerEventObserver for F
where
    F: Fn(&WorkerOperationalEvent) + Send + Sync,
{
    fn on_event(&self, event: &WorkerOperationalEvent) {
        self(event);
    }
}

impl<T> WorkerEventObserver for Arc<T>
where
    T: WorkerEventObserver + ?Sized,
{
    fn on_event(&self, event: &WorkerOperationalEvent) {
        (**self).on_event(event);
    }
}

/// Process-local counters for events the dispatcher could not deliver.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerEventStats {
    /// Events not delivered because the queue was full, the dispatcher was
    /// closed, or shutdown discarded them.
    pub dropped: u64,
    /// Observer calls that panicked.
    pub failed: u64,
}

#[derive(Debug, Default)]
pub(crate) struct EventStatsShared {
    dropped: AtomicU64,
    failed: AtomicU64,
}

impl EventStatsShared {
    fn add_dropped(&self, count: u64) {
        self.dropped.fetch_add(count, Ordering::Relaxed);
    }

    fn add_failed(&self, count: u64) {
        self.failed.fetch_add(count, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self) -> WorkerEventStats {
        WorkerEventStats {
            dropped: self.dropped.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
        }
    }
}

/// Current-run stats plus the last completed run's snapshot.
///
/// A dispatcher thread can outlive worker shutdown. Keeping its counters
/// behind a per-run slot prevents a late observer failure from changing the
/// next run's numbers.
#[derive(Debug, Default)]
pub(crate) struct EventStatsSlot {
    current: Mutex<Option<Arc<EventStatsShared>>>,
    last: Mutex<WorkerEventStats>,
}

impl EventStatsSlot {
    pub(crate) fn reset(&self) {
        *lock(&self.current) = None;
        *lock(&self.last) = WorkerEventStats::default();
    }

    pub(crate) fn begin(&self, stats: Arc<EventStatsShared>) {
        *lock(&self.current) = Some(stats);
    }

    pub(crate) fn finish(&self, stats: Option<&EventStatsShared>) {
        if let Some(stats) = stats {
            *lock(&self.last) = stats.snapshot();
        }
        *lock(&self.current) = None;
    }

    pub(crate) fn snapshot(&self) -> WorkerEventStats {
        let current = lock(&self.current).clone();
        match current {
            Some(stats) => stats.snapshot(),
            None => *lock(&self.last),
        }
    }
}

struct QueueState {
    queue: VecDeque<WorkerOperationalEvent>,
    accepting: bool,
}

struct DispatcherInner {
    observer: Arc<dyn WorkerEventObserver>,
    capacity: usize,
    state: Mutex<QueueState>,
    ready: Condvar,
    stats: Arc<EventStatsShared>,
    #[cfg(test)]
    waiting: AtomicBool,
}

/// Bounded, panic-isolating dispatcher for worker operational events.
///
/// `emit` never waits for the observer. A full queue drops the event and
/// increments the drop counter. Observer panics are caught on the dispatcher
/// thread and increment the failure counter.
pub(crate) struct WorkerEventDispatcher {
    inner: Arc<DispatcherInner>,
}

impl WorkerEventDispatcher {
    pub(crate) fn start(
        observer: Arc<dyn WorkerEventObserver>,
        capacity: usize,
        stats: Arc<EventStatsShared>,
    ) -> Self {
        let inner = Arc::new(DispatcherInner {
            observer,
            capacity: capacity.max(1),
            state: Mutex::new(QueueState {
                queue: VecDeque::new(),
                accepting: true,
            }),
            ready: Condvar::new(),
            stats,
            #[cfg(test)]
            waiting: AtomicBool::new(false),
        });
        thread::Builder::new()
            .name("durable-nats-sdk-events".to_owned())
            .spawn({
                let inner = Arc::clone(&inner);
                move || run_dispatcher(inner)
            })
            .expect("operational event dispatcher thread must start");
        Self { inner }
    }

    pub(crate) fn emit(&self, event: WorkerOperationalEvent) {
        let mut state = lock(&self.inner.state);
        if !state.accepting {
            self.inner.stats.add_dropped(1);
            return;
        }
        if state.queue.len() >= self.inner.capacity {
            self.inner.stats.add_dropped(1);
            counters::set_event_queue_entries(state.queue.len());
            return;
        }
        state.queue.push_back(event);
        counters::set_event_queue_entries(state.queue.len());
        self.inner.ready.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> WorkerEventStats {
        self.inner.stats.snapshot()
    }

    #[cfg(test)]
    fn wait_until_waiting(&self) {
        // Bound by wall clock, not by iterations: how many yields fit before
        // a loaded host schedules the dispatcher thread is unbounded.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if self.inner.waiting.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("dispatcher did not wait");
    }

    pub(crate) fn shutdown(&self) {
        let mut state = lock(&self.inner.state);
        state.accepting = false;
        let queued = state.queue.len() as u64;
        state.queue.clear();
        counters::set_event_queue_entries(0);
        self.inner.stats.add_dropped(queued);
        self.inner.ready.notify_all();
    }
}

impl Drop for WorkerEventDispatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_dispatcher(inner: Arc<DispatcherInner>) {
    let _thread_guard = counters::dispatcher_thread();
    loop {
        let event = {
            let mut state = lock(&inner.state);
            while state.queue.is_empty() {
                if !state.accepting {
                    return;
                }
                #[cfg(test)]
                inner.waiting.store(true, Ordering::SeqCst);
                state = wait(&inner.ready, state);
                #[cfg(test)]
                inner.waiting.store(false, Ordering::SeqCst);
            }
            let event = state.queue.pop_front().expect("queue is not empty");
            counters::set_event_queue_entries(state.queue.len());
            event
        };
        let result = catch_unwind(AssertUnwindSafe(|| inner.observer.on_event(&event)));
        if result.is_err() {
            inner.stats.add_failed(1);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn wait<'a, T>(condvar: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    condvar
        .wait(guard)
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct SuspensionEntry {
    task_id: String,
    version: i32,
    at: Instant,
}

/// Bounded process-local record of when this worker suspended a task.
pub(crate) struct SuspensionTracker {
    entries: Mutex<VecDeque<SuspensionEntry>>,
    capacity: usize,
}

impl SuspensionTracker {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(VecDeque::new()),
            capacity: capacity.max(1),
        }
    }

    pub(crate) fn record(&self, task_id: &str, version: i32, at: Instant) {
        let mut entries = lock(&self.entries);
        entries.retain(|entry| entry.task_id != task_id);
        while entries.len() >= self.capacity {
            entries.pop_front();
        }
        entries.push_back(SuspensionEntry {
            task_id: task_id.to_owned(),
            version,
            at,
        });
        counters::set_suspension_entries(entries.len());
    }

    pub(crate) fn take(&self, task_id: &str, version: i32) -> Option<Instant> {
        let mut entries = lock(&self.entries);
        let index = entries.iter().position(|entry| entry.task_id == task_id)?;
        let entry = entries.remove(index)?;
        counters::set_suspension_entries(entries.len());
        if entry.version != version {
            return None;
        }
        Some(entry.at)
    }

    pub(crate) fn clear(&self) {
        lock(&self.entries).clear();
        counters::set_suspension_entries(0);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.entries).len()
    }
}

impl Drop for SuspensionTracker {
    fn drop(&mut self) {
        counters::set_suspension_entries(0);
    }
}

/// Mutable replay accounting for one handler execution.
pub(crate) struct ReplayTracker {
    replayed_steps: AtomicU64,
    matched: AtomicBool,
}

impl ReplayTracker {
    fn new() -> Self {
        Self {
            replayed_steps: AtomicU64::new(0),
            matched: AtomicBool::new(true),
        }
    }

    fn record_step(&self) {
        self.replayed_steps.fetch_add(1, Ordering::Relaxed);
    }

    fn mark_diverged(&self) {
        self.matched.store(false, Ordering::Relaxed);
    }

    fn snapshot(&self) -> (u64, bool) {
        (
            self.replayed_steps.load(Ordering::Relaxed),
            self.matched.load(Ordering::Relaxed),
        )
    }
}

struct AttemptState {
    outcome: Option<HandlerOutcome>,
    suspended_at: Option<Instant>,
}

/// Per-attempt event state. Dropping it emits the replay and handler-finished
/// events exactly once.
pub(crate) struct AttemptEvents {
    runtime: Arc<EventRuntime>,
    task_id: String,
    acquired_version: i32,
    replay: Arc<ReplayTracker>,
    state: Mutex<AttemptState>,
}

impl AttemptEvents {
    pub(crate) fn start(
        runtime: Arc<EventRuntime>,
        task_id: &str,
        delivery_version: i32,
        acquired_version: i32,
    ) -> Self {
        runtime.emit(WorkerOperationalEvent::HandlerAdmitted);
        if let Some(suspended_at) = runtime.suspensions.take(task_id, delivery_version) {
            runtime.emit(WorkerOperationalEvent::WaitLatency {
                wait_ms: elapsed_ms(suspended_at.elapsed()),
            });
        }
        Self {
            runtime,
            task_id: task_id.to_owned(),
            acquired_version,
            replay: Arc::new(ReplayTracker::new()),
            state: Mutex::new(AttemptState {
                outcome: None,
                suspended_at: None,
            }),
        }
    }

    pub(crate) fn set_outcome(&self, outcome: HandlerOutcome) {
        let mut state = lock(&self.state);
        state.outcome = Some(match state.outcome {
            Some(HandlerOutcome::LostOwnership) => HandlerOutcome::LostOwnership,
            Some(_) if outcome == HandlerOutcome::LostOwnership => HandlerOutcome::LostOwnership,
            Some(existing) => existing,
            None => outcome,
        });
    }

    pub(crate) fn note_suspend_started(&self, at: Instant) {
        lock(&self.state).suspended_at = Some(at);
    }

    pub(crate) fn commit_suspension(&self) {
        let suspended_at = lock(&self.state).suspended_at.take();
        if let Some(at) = suspended_at {
            self.runtime
                .suspensions
                .record(&self.task_id, self.acquired_version, at);
        }
    }

    pub(crate) fn record_replayed_step(&self) {
        self.replay.record_step();
    }

    pub(crate) fn mark_replay_diverged(&self) {
        self.replay.mark_diverged();
    }

    fn finish(&self, outcome: HandlerOutcome) {
        if outcome == HandlerOutcome::LostOwnership {
            self.runtime.emit_ownership_lost(
                &self.task_id,
                self.acquired_version,
                OwnershipLossReason::LeaseConflict,
            );
        }
        let (replayed_steps, matched) = self.replay.snapshot();
        if replayed_steps > 0 || !matched {
            self.runtime.emit(WorkerOperationalEvent::ReplayPerformed {
                replayed_steps,
                matched,
            });
        }
        self.runtime
            .emit(WorkerOperationalEvent::HandlerFinished { outcome });
    }
}

impl Drop for AttemptEvents {
    fn drop(&mut self) {
        let outcome = lock(&self.state)
            .outcome
            .take()
            .unwrap_or(HandlerOutcome::Abandoned);
        self.finish(outcome);
    }
}

/// The worker-local state shared by one dispatcher and its suspension map.
pub(crate) struct EventRuntime {
    dispatcher: WorkerEventDispatcher,
    suspensions: SuspensionTracker,
    ownership_seen: Mutex<HashSet<(String, i32)>>,
}

impl EventRuntime {
    pub(crate) fn start(
        observer: Arc<dyn WorkerEventObserver>,
        queue_capacity: usize,
        stats: Arc<EventStatsShared>,
    ) -> Self {
        Self {
            dispatcher: WorkerEventDispatcher::start(observer, queue_capacity, stats),
            suspensions: SuspensionTracker::new(SUSPENSION_TRACKING_CAPACITY),
            ownership_seen: Mutex::new(HashSet::new()),
        }
    }

    pub(crate) fn emit(&self, event: WorkerOperationalEvent) {
        self.dispatcher.emit(event);
    }

    pub(crate) fn emit_ownership_lost(
        &self,
        task_id: &str,
        version: i32,
        reason: OwnershipLossReason,
    ) {
        let key = (task_id.to_owned(), version);
        let first = {
            let mut seen = lock(&self.ownership_seen);
            if seen.contains(&key) {
                false
            } else {
                if seen.len() >= OWNERSHIP_DEDUP_CAPACITY {
                    seen.clear();
                }
                seen.insert(key);
                counters::set_ownership_dedupe_entries(seen.len());
                true
            }
        };
        if first {
            self.emit(WorkerOperationalEvent::OwnershipLost { reason });
        }
    }

    pub(crate) fn shutdown(&self) {
        self.dispatcher.shutdown();
        self.suspensions.clear();
        lock(&self.ownership_seen).clear();
        counters::set_ownership_dedupe_entries(0);
    }
}

impl Drop for EventRuntime {
    fn drop(&mut self) {
        counters::set_ownership_dedupe_entries(0);
        counters::set_event_queue_entries(0);
    }
}

#[inline]
pub(crate) fn with_attempt(attempt: &Option<Arc<AttemptEvents>>, f: impl FnOnce(&AttemptEvents)) {
    if let Some(attempt) = attempt {
        f(attempt);
    }
}

fn elapsed_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::sync::mpsc;

    struct CountingAllocator;

    static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

    thread_local! {
        static COUNT_ALLOCATIONS: Cell<bool> = const { Cell::new(false) };
    }

    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if COUNT_ALLOCATIONS.try_with(Cell::get).unwrap_or(false) {
                ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            }
            System.alloc(layout)
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            System.dealloc(ptr, layout);
        }
    }

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    /// Upper bound for waiting on another thread. Waits return as soon as the
    /// event arrives, so the bound only matters on a starved host, where a
    /// short one turns scheduling delay into a failure.
    const EVENT_WAIT: Duration = Duration::from_secs(30);

    fn observer_fn(
        f: impl Fn(&WorkerOperationalEvent) + Send + Sync + 'static,
    ) -> Arc<dyn WorkerEventObserver> {
        Arc::new(f)
    }

    #[test]
    fn event_inventory_is_bounded() {
        let events = [
            WorkerOperationalEvent::HandlerAdmitted,
            WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Completed,
            },
            WorkerOperationalEvent::ReplayPerformed {
                replayed_steps: 2,
                matched: true,
            },
            WorkerOperationalEvent::WaitLatency { wait_ms: 15 },
            WorkerOperationalEvent::OwnershipLost {
                reason: OwnershipLossReason::LeaseConflict,
            },
        ];
        let rendered: Vec<String> = events.iter().map(WorkerOperationalEvent::render).collect();
        assert_eq!(
            rendered,
            vec![
                "event=handler_admitted unit=count",
                "event=handler_finished unit=count outcome=completed",
                "event=replay_performed unit=count replayed_steps=2 matched=true",
                "event=wait_latency unit=ms wait_ms=15",
                "event=ownership_lost unit=count reason=lease_conflict",
            ]
        );
        for event in &events {
            for (name, _) in event.fields() {
                assert!(!name.ends_with("_id"), "identifier field {name}");
                assert!(!name.contains("task"), "identifier field {name}");
            }
        }
    }

    #[test]
    fn default_capacities_are_1024() {
        assert_eq!(DEFAULT_OBSERVER_QUEUE_CAPACITY, 1024);
        assert_eq!(SUSPENSION_TRACKING_CAPACITY, 1024);
    }

    #[test]
    fn full_queue_drops_and_counts() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let dispatcher = WorkerEventDispatcher::start(
            observer_fn(move |_| {
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            }),
            1,
            Arc::new(EventStatsShared::default()),
        );
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        entered_rx.recv_timeout(EVENT_WAIT).unwrap();
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        assert_eq!(dispatcher.stats().dropped, 1);
        let _ = release_tx.send(());
        dispatcher.shutdown();
    }

    #[test]
    fn emit_after_shutdown_counts_as_dropped() {
        let dispatcher = WorkerEventDispatcher::start(
            observer_fn(|_| {}),
            1,
            Arc::new(EventStatsShared::default()),
        );
        dispatcher.shutdown();
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        assert_eq!(dispatcher.stats().dropped, 1);
    }

    #[test]
    fn shutdown_counts_queued_events_as_dropped() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let dispatcher = WorkerEventDispatcher::start(
            observer_fn(move |_| {
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            }),
            8,
            Arc::new(EventStatsShared::default()),
        );
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        entered_rx.recv_timeout(EVENT_WAIT).unwrap();
        for _ in 0..3 {
            dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        }
        dispatcher.shutdown();
        assert_eq!(dispatcher.stats().dropped, 3);
        let _ = release_tx.send(());
    }

    #[test]
    fn shutdown_discards_queued_events() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let delivered = Arc::new(AtomicU64::new(0));
        let observer_delivered = delivered.clone();
        let dispatcher = WorkerEventDispatcher::start(
            observer_fn(move |_| {
                observer_delivered.fetch_add(1, Ordering::SeqCst);
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            }),
            8,
            Arc::new(EventStatsShared::default()),
        );
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        entered_rx.recv_timeout(EVENT_WAIT).unwrap();
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        dispatcher.shutdown();
        let _ = release_tx.send(());
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(delivered.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn stats_slot_reset_clears_last_snapshot() {
        let slot = EventStatsSlot::default();
        let stats = Arc::new(EventStatsShared::default());
        stats.add_failed(2);
        slot.finish(Some(&stats));
        assert_eq!(
            slot.snapshot(),
            WorkerEventStats {
                dropped: 0,
                failed: 2,
            }
        );
        slot.reset();
        assert_eq!(slot.snapshot(), WorkerEventStats::default());
    }

    #[test]
    fn slow_observer_does_not_block_emit() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let dispatcher = WorkerEventDispatcher::start(
            observer_fn(move |_| {
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            }),
            1024,
            Arc::new(EventStatsShared::default()),
        );
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        entered_rx.recv_timeout(EVENT_WAIT).unwrap();
        let started = std::time::Instant::now();
        for _ in 0..100 {
            dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        }
        assert!(started.elapsed() < EVENT_WAIT);
        let _ = release_tx.send(());
        dispatcher.shutdown();
    }

    #[test]
    fn throwing_observer_is_counted_and_dispatcher_continues() {
        let (seen_tx, seen_rx) = mpsc::channel();
        let dispatcher = WorkerEventDispatcher::start(
            observer_fn(move |event| {
                if event == &WorkerOperationalEvent::HandlerAdmitted {
                    panic!("observer failure");
                }
                let _ = seen_tx.send(event.name());
            }),
            8,
            Arc::new(EventStatsShared::default()),
        );
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        dispatcher.emit(WorkerOperationalEvent::WaitLatency { wait_ms: 1 });
        assert_eq!(seen_rx.recv_timeout(EVENT_WAIT).unwrap(), "wait_latency");
        assert_eq!(dispatcher.stats().failed, 1);
        dispatcher.shutdown();
    }

    #[test]
    fn shutdown_does_not_wait_for_never_returning_observer() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let dispatcher = WorkerEventDispatcher::start(
            observer_fn(move |_| {
                let _ = entered_tx.send(());
                loop {
                    thread::park();
                }
            }),
            1,
            Arc::new(EventStatsShared::default()),
        );
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
        entered_rx.recv_timeout(EVENT_WAIT).unwrap();
        let started = std::time::Instant::now();
        dispatcher.shutdown();
        assert_eq!(dispatcher.stats().dropped, 0);
        assert!(started.elapsed() < EVENT_WAIT);
    }

    #[test]
    fn suspension_tracker_requires_the_same_version() {
        let tracker = SuspensionTracker::new(4);
        tracker.record("task", 3, Instant::now());
        assert!(tracker.take("task", 4).is_none());
        assert!(tracker.take("task", 3).is_none());
    }

    #[test]
    fn suspension_tracker_is_bounded() {
        let tracker = SuspensionTracker::new(4);
        for index in 0..9 {
            tracker.record(&format!("task-{index}"), 1, Instant::now());
        }
        assert_eq!(tracker.len(), 4);
        assert!(tracker.take("task-0", 1).is_none());
        assert!(tracker.take("task-8", 1).is_some());
    }

    #[test]
    fn suspension_tracker_replaces_same_task() {
        let tracker = SuspensionTracker::new(4);
        let first = Instant::now();
        let second = first + Duration::from_secs(1);
        tracker.record("task", 1, first);
        tracker.record("task", 2, second);
        assert_eq!(tracker.len(), 1);
        let at = tracker.take("task", 2).unwrap();
        assert_eq!(at, second);
    }

    #[test]
    fn suspension_tracker_take_removes_entry() {
        let tracker = SuspensionTracker::new(4);
        tracker.record("task", 1, Instant::now());
        assert!(tracker.take("task", 1).is_some());
        assert_eq!(tracker.len(), 0);
    }

    #[test]
    fn shutdown_clears_suspension_records() {
        let runtime = EventRuntime::start(
            observer_fn(|_| {}),
            1,
            Arc::new(EventStatsShared::default()),
        );
        runtime.suspensions.record("task", 1, Instant::now());
        runtime.shutdown();
        assert_eq!(runtime.suspensions.len(), 0);
    }

    #[test]
    fn shutdown_clears_ownership_dedupe_records() {
        let runtime = EventRuntime::start(
            observer_fn(|_| {}),
            1,
            Arc::new(EventStatsShared::default()),
        );
        runtime.emit_ownership_lost("task", 1, OwnershipLossReason::LeaseConflict);
        assert_eq!(lock(&runtime.ownership_seen).len(), 1);
        runtime.shutdown();
        assert!(lock(&runtime.ownership_seen).is_empty());
    }

    #[test]
    fn ownership_dedup_is_bounded() {
        let runtime = EventRuntime::start(
            observer_fn(|_| {}),
            1,
            Arc::new(EventStatsShared::default()),
        );
        for index in 0..(OWNERSHIP_DEDUP_CAPACITY as i32 + 1) {
            runtime.emit_ownership_lost("task", index, OwnershipLossReason::LeaseConflict);
        }
        assert!(lock(&runtime.ownership_seen).len() <= OWNERSHIP_DEDUP_CAPACITY);
        runtime.shutdown();
    }

    #[test]
    fn disabled_emission_does_not_allocate_or_build_events() {
        let absent: Option<Arc<AttemptEvents>> = None;
        let mut built = 0u64;
        ALLOCATIONS.store(0, Ordering::Relaxed);
        COUNT_ALLOCATIONS.with(|flag| flag.set(true));
        for _ in 0..200_000 {
            with_attempt(&absent, |_| {
                built += 1;
                std::hint::black_box(WorkerOperationalEvent::ReplayPerformed {
                    replayed_steps: 1,
                    matched: true,
                });
            });
            std::hint::black_box(&absent);
        }
        COUNT_ALLOCATIONS.with(|flag| flag.set(false));
        assert_eq!(built, 0);
        assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), 0);
    }

    struct DropSignal(Arc<AtomicBool>);

    impl WorkerEventObserver for DropSignal {
        fn on_event(&self, _event: &WorkerOperationalEvent) {}
    }

    impl Drop for DropSignal {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn shutdown_releases_idle_observer() {
        let dropped = Arc::new(AtomicBool::new(false));
        let observer = Arc::new(DropSignal(dropped.clone()));
        let weak = Arc::downgrade(&observer);
        let dispatcher =
            WorkerEventDispatcher::start(observer, 1, Arc::new(EventStatsShared::default()));
        dispatcher.wait_until_waiting();
        dispatcher.shutdown();
        drop(dispatcher);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while (weak.upgrade().is_some() || !dropped.load(Ordering::SeqCst))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(weak.upgrade().is_none(), "observer is still alive");
        assert!(dropped.load(Ordering::SeqCst), "observer drop did not run");
    }

    #[test]
    fn handler_finished_outcome_precedence_is_first_then_lost() {
        let (tx, rx) = mpsc::channel();
        let runtime = Arc::new(EventRuntime::start(
            observer_fn(move |event| {
                let _ = tx.send(*event);
            }),
            8,
            Arc::new(EventStatsShared::default()),
        ));
        let first = AttemptEvents::start(runtime.clone(), "task-1", 0, 1);
        first.set_outcome(HandlerOutcome::Failed);
        first.set_outcome(HandlerOutcome::Completed);
        drop(first);
        let second = AttemptEvents::start(runtime.clone(), "task-2", 0, 1);
        second.set_outcome(HandlerOutcome::Failed);
        second.set_outcome(HandlerOutcome::LostOwnership);
        drop(second);

        let mut finished = Vec::new();
        let deadline = std::time::Instant::now() + EVENT_WAIT;
        while finished.len() < 2 {
            assert!(std::time::Instant::now() < deadline, "missing finishes");
            if let Ok(WorkerOperationalEvent::HandlerFinished { outcome }) =
                rx.recv_timeout(Duration::from_millis(10))
            {
                finished.push(outcome);
            }
        }
        assert_eq!(
            finished,
            vec![HandlerOutcome::Failed, HandlerOutcome::LostOwnership]
        );
        runtime.shutdown();
    }
}
