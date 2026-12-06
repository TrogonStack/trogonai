use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

const ROOT: &str = "/tmp/workspace";

fn home() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    (Arc::clone(&dir), PrivateStore::new(dir))
}

fn moment() -> (FixedClock, FixedTimer, CancelToken) {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    (clock, timer, CancelToken::new())
}

fn runtime_with_store() -> (Arc<MemoryPrivateDir>, PromptHistoryRuntime) {
    let (dir, home) = home();
    let mut runtime = PromptHistoryRuntime::new();
    assert_eq!(
        block_on(runtime.initialize(
            Some(&home),
            "/home/.trogonai-agent/history.jsonl",
            true,
            true,
            &Tracer::disabled(),
        )),
        InitializeOutcome::Available
    );
    (dir, runtime)
}

async fn record(runtime: &mut PromptHistoryRuntime, at: i64, text: &str) -> RecordOutcome {
    let (clock, timer, cancel) = moment();
    runtime
        .record_accepted(
            UnixMillis::new(at),
            ROOT,
            &DurableBytes::from(text),
            PromptHistoryContext {
                clock: &clock,
                timer: &timer,
                cancel: &cancel,
                tracer: &Tracer::disabled(),
            },
        )
        .await
}

#[test]
fn enabled_history_loads_entries_and_tracks_the_count() {
    let (_dir, mut runtime) = runtime_with_store();
    assert_eq!(block_on(record(&mut runtime, 1, "one")), RecordOutcome::Appended);
    assert_eq!(block_on(record(&mut runtime, 2, "two")), RecordOutcome::Appended);

    let entries = block_on(runtime.load_recent(ROOT, 100)).expect("history loads");

    assert_eq!(runtime.loaded_count(), 2);
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.as_str().expect("text"))
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
}

#[test]
fn disabled_or_unavailable_history_does_not_load_or_append() {
    let mut runtime = PromptHistoryRuntime::new();
    assert_eq!(
        block_on(runtime.initialize(None, "/unused/history.jsonl", true, false, &Tracer::disabled(),)),
        InitializeOutcome::Unavailable
    );
    assert_eq!(
        block_on(record(&mut runtime, 1, "prompt")),
        RecordOutcome::SkippedUnavailable
    );

    runtime.disable();
    assert_eq!(
        block_on(record(&mut runtime, 2, "prompt")),
        RecordOutcome::SkippedDisabled
    );
    assert!(
        block_on(runtime.load_recent(ROOT, 100))
            .expect("disabled is empty")
            .is_empty()
    );
    assert_eq!(runtime.loaded_count(), 0);
}

#[derive(Default)]
struct FailingThenWorking {
    failures_left: Mutex<usize>,
    entries: Mutex<Vec<DurableBytes>>,
}

#[async_trait]
impl PromptHistoryProvider for FailingThenWorking {
    async fn recent(&self, _: &str, _: usize) -> Result<Vec<DurableBytes>, PromptHistoryError> {
        Ok(self.entries.lock().expect("a lock").clone())
    }

    async fn append(&self, _: UnixMillis, _: &str, text: &DurableBytes) -> Result<AppendOutcome, PromptHistoryError> {
        let mut failures = self.failures_left.lock().expect("a lock");
        if *failures != 0 {
            *failures -= 1;
            return Err(PromptHistoryError::Busy);
        }
        self.entries.lock().expect("a lock").push(text.clone());
        Ok(AppendOutcome::Appended)
    }

    async fn clear_workspace(&self, _: &str) -> Result<(), PromptHistoryError> {
        self.entries.lock().expect("a lock").clear();
        Ok(())
    }
}

#[test]
fn one_warning_is_emitted_per_failure_interval_and_success_resets_it() {
    let provider = Arc::new(FailingThenWorking {
        failures_left: Mutex::new(2),
        ..FailingThenWorking::default()
    });
    let mut runtime = PromptHistoryRuntime::new();
    runtime.initialize_with_provider(true, provider.clone());

    assert_eq!(block_on(record(&mut runtime, 1, "one")), RecordOutcome::Warning);
    assert_eq!(block_on(record(&mut runtime, 2, "two")), RecordOutcome::TraceOnly);
    assert_eq!(block_on(record(&mut runtime, 3, "three")), RecordOutcome::Appended);
    *provider.failures_left.lock().expect("a lock") = 1;
    assert_eq!(block_on(record(&mut runtime, 4, "four")), RecordOutcome::Warning);
    assert_eq!(runtime.last_append_error(), Some(&PromptHistoryError::Busy));
}

#[test]
fn clearing_remains_available_while_recording_is_disabled() {
    let (_dir, mut runtime) = runtime_with_store();
    assert_eq!(block_on(record(&mut runtime, 1, "saved")), RecordOutcome::Appended);
    runtime.disable();
    let (clock, timer, cancel) = moment();

    block_on(runtime.clear_workspace(
        ROOT,
        PromptHistoryContext {
            clock: &clock,
            timer: &timer,
            cancel: &cancel,
            tracer: &Tracer::disabled(),
        },
    ))
    .expect("disabled history can be cleared");
    let entries =
        block_on(runtime.load_recent_including_disabled(ROOT, 100)).expect("cleared history can be inspected");

    assert!(entries.is_empty());
    assert_eq!(runtime.loaded_count(), 0);
}

#[test]
fn a_startup_read_failure_can_disable_writes_without_changing_the_preference() {
    let (_dir, mut runtime) = runtime_with_store();
    runtime.disable_writes();

    assert!(runtime.is_enabled());
    assert_eq!(
        block_on(record(&mut runtime, 1, "not written")),
        RecordOutcome::SkippedUnavailable
    );
    assert!(
        block_on(runtime.load_recent(ROOT, 100))
            .expect("reads remain enabled")
            .is_empty()
    );
}
