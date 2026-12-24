//! Process-local counters for SDK resource accounting.
//!
//! The counters are a test hook. They are cheap atomics so the SDK can keep
//! them compiled in integration tests, where `cfg(test)` is not available.
//! They count SDK-owned resources only; callers add their own subscriptions,
//! tasks, and timers.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

/// Snapshot of the SDK-owned process resource counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessResourceCounts {
    pub active_sleeps: usize,
    pub active_intervals: usize,
    pub active_timeouts: usize,
    pub timer_loops: usize,
    pub dispatcher_threads: usize,
    pub heartbeat_loops: usize,
    pub heartbeat_tasks: usize,
    pub heartbeat_warned_entries: usize,
    pub handler_tasks: usize,
    pub delivery_dedupe_entries: usize,
    pub suspension_entries: usize,
    pub ownership_dedupe_entries: usize,
    pub event_queue_entries: usize,
}

macro_rules! counter {
    ($name:ident, $field:ident) => {
        static $name: AtomicUsize = AtomicUsize::new(0);

        pub(crate) fn $field() -> &'static AtomicUsize {
            &$name
        }
    };
}

counter!(ACTIVE_SLEEPS, active_sleeps);
counter!(ACTIVE_INTERVALS, active_intervals);
counter!(ACTIVE_TIMEOUTS, active_timeouts);
counter!(TIMER_LOOPS, timer_loops);
counter!(DISPATCHER_THREADS, dispatcher_threads);
counter!(HEARTBEAT_LOOPS, heartbeat_loops);
counter!(HEARTBEAT_TASKS, heartbeat_tasks);
counter!(HEARTBEAT_WARNED_ENTRIES, heartbeat_warned_entries);
counter!(HANDLER_TASKS, handler_tasks);
counter!(DELIVERY_DEDUPE_ENTRIES, delivery_dedupe_entries);
counter!(SUSPENSION_ENTRIES, suspension_entries);
counter!(OWNERSHIP_DEDUPE_ENTRIES, ownership_dedupe_entries);
counter!(EVENT_QUEUE_ENTRIES, event_queue_entries);

fn increment(counter: &'static AtomicUsize) {
    counter.fetch_add(1, Ordering::SeqCst);
}

fn decrement(counter: &'static AtomicUsize) {
    let previous = counter.fetch_sub(1, Ordering::SeqCst);
    debug_assert!(previous > 0, "resource counter underflow");
}

/// Decrements one live-resource counter when dropped.
pub(crate) struct LiveGuard {
    counter: &'static AtomicUsize,
}

impl LiveGuard {
    fn new(counter: &'static AtomicUsize) -> Self {
        increment(counter);
        Self { counter }
    }
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        decrement(self.counter);
    }
}

pub(crate) fn sleep() -> LiveGuard {
    LiveGuard::new(active_sleeps())
}

pub(crate) fn interval() -> LiveGuard {
    LiveGuard::new(active_intervals())
}

pub(crate) fn timeout() -> LiveGuard {
    LiveGuard::new(active_timeouts())
}

pub(crate) fn timer_loop() -> LiveGuard {
    LiveGuard::new(timer_loops())
}

pub(crate) fn dispatcher_thread() -> LiveGuard {
    LiveGuard::new(dispatcher_threads())
}

pub(crate) fn heartbeat_loop() -> LiveGuard {
    LiveGuard::new(heartbeat_loops())
}

pub(crate) fn handler_task() -> LiveGuard {
    LiveGuard::new(handler_tasks())
}

pub(crate) fn set_heartbeat_tasks(count: usize) {
    heartbeat_tasks().store(count, Ordering::SeqCst);
}

pub(crate) fn set_heartbeat_warned_entries(count: usize) {
    heartbeat_warned_entries().store(count, Ordering::SeqCst);
}

pub(crate) fn add_delivery_dedupe_entry() {
    increment(delivery_dedupe_entries());
}

pub(crate) fn remove_delivery_dedupe_entry() {
    decrement(delivery_dedupe_entries());
}

pub(crate) fn set_suspension_entries(count: usize) {
    suspension_entries().store(count, Ordering::SeqCst);
}

pub(crate) fn set_ownership_dedupe_entries(count: usize) {
    ownership_dedupe_entries().store(count, Ordering::SeqCst);
}

pub(crate) fn set_event_queue_entries(count: usize) {
    event_queue_entries().store(count, Ordering::SeqCst);
}

/// Snapshot of the SDK-owned process resource counters.
pub fn snapshot() -> ProcessResourceCounts {
    ProcessResourceCounts {
        active_sleeps: active_sleeps().load(Ordering::SeqCst),
        active_intervals: active_intervals().load(Ordering::SeqCst),
        active_timeouts: active_timeouts().load(Ordering::SeqCst),
        timer_loops: timer_loops().load(Ordering::SeqCst),
        dispatcher_threads: dispatcher_threads().load(Ordering::SeqCst),
        heartbeat_loops: heartbeat_loops().load(Ordering::SeqCst),
        heartbeat_tasks: heartbeat_tasks().load(Ordering::SeqCst),
        heartbeat_warned_entries: heartbeat_warned_entries().load(Ordering::SeqCst),
        handler_tasks: handler_tasks().load(Ordering::SeqCst),
        delivery_dedupe_entries: delivery_dedupe_entries().load(Ordering::SeqCst),
        suspension_entries: suspension_entries().load(Ordering::SeqCst),
        ownership_dedupe_entries: ownership_dedupe_entries().load(Ordering::SeqCst),
        event_queue_entries: event_queue_entries().load(Ordering::SeqCst),
    }
}

/// Exercise the suspension counter in a clean test process.
#[doc(hidden)]
pub fn exercise_suspension_counter() -> (usize, usize) {
    use crate::events::SuspensionTracker;
    use tokio::time::Instant;

    let tracker = SuspensionTracker::new(4);
    for index in 0..3 {
        tracker.record(&format!("task-{index}"), 1, Instant::now());
    }
    let before = suspension_entries().load(Ordering::SeqCst);
    tracker.clear();
    let after = suspension_entries().load(Ordering::SeqCst);
    (before, after)
}

/// Exercise the ownership dedupe counter in a clean test process.
#[doc(hidden)]
pub fn exercise_ownership_dedupe_counter() -> (usize, usize) {
    use crate::events::{EventRuntime, EventStatsShared, OwnershipLossReason};

    let runtime = EventRuntime::start(
        std::sync::Arc::new(|_: &crate::events::WorkerOperationalEvent| {}),
        8,
        std::sync::Arc::new(EventStatsShared::default()),
    );
    for version in 0..3 {
        runtime.emit_ownership_lost("task", version, OwnershipLossReason::LeaseConflict);
    }
    let before = ownership_dedupe_entries().load(Ordering::SeqCst);
    runtime.shutdown();
    let after = ownership_dedupe_entries().load(Ordering::SeqCst);
    (before, after)
}

/// Exercise the event queue counter in a clean test process.
#[doc(hidden)]
pub fn exercise_event_queue_counter() -> (usize, usize) {
    use crate::events::{EventStatsShared, WorkerEventDispatcher, WorkerOperationalEvent};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let observer_release = release.clone();
    let dispatcher = WorkerEventDispatcher::start(
        Arc::new(move |_: &WorkerOperationalEvent| {
            let _ = entered_tx.send(());
            let (lock, ready) = &*observer_release;
            let mut released = lock.lock().unwrap_or_else(|error| error.into_inner());
            while !*released {
                released = ready
                    .wait(released)
                    .unwrap_or_else(|error| error.into_inner());
            }
        }),
        8,
        Arc::new(EventStatsShared::default()),
    );
    dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
    entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    for _ in 0..3 {
        dispatcher.emit(WorkerOperationalEvent::HandlerAdmitted);
    }
    let before = event_queue_entries().load(Ordering::SeqCst);
    dispatcher.shutdown();
    let after = event_queue_entries().load(Ordering::SeqCst);
    {
        let (lock, ready) = &*release;
        *lock.lock().unwrap_or_else(|error| error.into_inner()) = true;
        ready.notify_all();
    }
    for _ in 0..1_000 {
        if dispatcher_threads().load(Ordering::SeqCst) == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    (before, after)
}

/// Exercise the warned-ownership counter in a clean test process.
#[doc(hidden)]
pub fn exercise_warned_ownership_counter() -> usize {
    let warned = std::sync::Mutex::new(std::collections::HashSet::new());
    for version in 0..3 {
        crate::worker::warn_ownership_lost_once(&warned, "task", version);
    }
    let count = heartbeat_warned_entries().load(Ordering::SeqCst);
    set_heartbeat_warned_entries(0);
    count
}
