//! End-to-end proof that the usage ledger's advisory lock bounds real
//! contention, and that the exact cancellation mechanism
//! `entry::mod::shutdown` relies on (`self.usage_publish_cancel.cancel()`)
//! actually cuts a lock wait short rather than only existing in source.
//!
//! Everything here opens a real directory on the real filesystem and takes a
//! real OS advisory lock through `trogonai_harness_host_native`. Two separate
//! `std::fs::File` opens of the same path in the same process still conflict
//! under `flock`, because the lock is scoped to the open file description, not
//! the process, so the "externally held" lock below is a genuine second
//! holder without needing a second process.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use trogonai_harness_host::{CancelToken, LeafName, Mode, PrivateFileHandle, PrivateStore};
use trogonai_harness_host_native::{BlockingTimer, SystemClock, open_private_dir};
use trogonai_harness_types::{
    GatewayTimestamp, GenerationCost, GenerationId, GenerationRecord, GenerationTokens, ModelId, Profile,
};
use trogonai_harness_usage_ledger::event::ProfileEvent;
use trogonai_harness_usage_ledger::profile::store::{AppendOutcome, LOCK_DEADLINE, LedgerError, Store};

struct ScratchDir {
    root: PathBuf,
}

static NEXT: AtomicU64 = AtomicU64::new(0);

impl ScratchDir {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let ordinal = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("trogonai-usage-ledger-lock-bounds-{label}-{stamp}-{ordinal}"));
        std::fs::create_dir_all(&root).expect("the platform temp root is writable");
        Self { root }
    }

    fn root(&self) -> PathBuf {
        self.root.canonicalize().expect("the scratch tree was just created")
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn home(path: &Path) -> PrivateStore {
    let dir = open_private_dir(path).expect("the scratch tree is a plain directory");
    PrivateStore::new(dir)
}

fn profile_leaf() -> LeafName {
    LeafName::new(Profile::DIR_NAME).expect("a name trogonai chose itself is a leaf name")
}

fn lock_leaf() -> LeafName {
    LeafName::new(trogonai_harness_usage_ledger::profile::store::USAGE_LOCK_FILE)
        .expect("a name trogonai chose itself is a leaf name")
}

/// Opens a second, independent handle on `usage.lock` and takes its OS lock,
/// standing in for another runtime process already holding the ledger.
async fn hold_lock_externally(home: &PrivateStore) -> Box<dyn PrivateFileHandle> {
    let profile = home
        .child(&profile_leaf())
        .await
        .expect("the profile directory can be created private");
    let file = profile
        .handle()
        .open_or_create_child_file(&lock_leaf(), Mode::PRIVATE_FILE)
        .await
        .expect("the lock file can be created")
        .into_handle();
    assert!(
        file.try_lock().await.expect("locks work on this host"),
        "the external handle must be the one holding the lock"
    );
    file
}

fn generation(suffix: char, created_at_ms: i64) -> ProfileEvent {
    let mut raw = String::from("gen_");
    raw.push_str(&"0".repeat(25));
    raw.push(suffix);
    ProfileEvent::Generation(GenerationRecord {
        id: GenerationId::parse(&raw).expect("a generation id"),
        created_at: GatewayTimestamp::from_millis(created_at_ms),
        model: ModelId::new("anthropic/claude-opus-4").expect("a model id"),
        cost: GenerationCost::new(0.25).expect("a cost"),
        tokens: GenerationTokens::new(120, 40, 8, 4, Some(16)).expect("token counts"),
        billable_web_search_calls: 0,
    })
}

fn clock() -> SystemClock {
    SystemClock::new()
}

fn timer() -> BlockingTimer {
    BlockingTimer
}

#[test]
fn an_externally_held_lock_blocks_append_event_until_the_deadline_elapses() {
    let scratch = ScratchDir::new("busy-append");
    let home = home(&scratch.root());
    let _held = futures_executor::block_on(hold_lock_externally(&home));

    let mut store = futures_executor::block_on(Store::open(&home)).expect("the ledger can open");
    let event = generation('A', 1);
    let cancel = CancelToken::new();

    let started = Instant::now();
    let outcome = futures_executor::block_on(store.append_event(&event, &clock(), &timer(), &cancel));
    let elapsed = started.elapsed();

    assert!(
        matches!(outcome, Err(LedgerError::Busy)),
        "an externally held lock must be reported as busy, got {outcome:?}"
    );
    assert!(
        elapsed >= LOCK_DEADLINE - Duration::from_millis(200),
        "a busy lock must be waited out for close to the full deadline, took {elapsed:?}"
    );
    assert!(
        elapsed < LOCK_DEADLINE + Duration::from_millis(3000),
        "the wait must still be bounded, took {elapsed:?}"
    );
}

#[test]
fn an_externally_held_lock_blocks_load_until_the_deadline_elapses() {
    let scratch = ScratchDir::new("busy-load");
    let home = home(&scratch.root());

    // `Store::load` never creates the profile; seed one so the lock file it
    // looks for through `lock_existing` is actually there to contend over.
    {
        let mut seeding = futures_executor::block_on(Store::open(&home)).expect("the ledger can open");
        futures_executor::block_on(seeding.append_event(&generation('B', 1), &clock(), &timer(), &CancelToken::new()))
            .expect("seeding the ledger with no contention succeeds");
    }

    let _held = futures_executor::block_on(hold_lock_externally(&home));
    let mut store = futures_executor::block_on(Store::open(&home)).expect("the ledger can open");
    let cancel = CancelToken::new();

    let started = Instant::now();
    let outcome = futures_executor::block_on(store.load(&clock(), &timer(), &cancel));
    let elapsed = started.elapsed();

    assert!(
        matches!(outcome, Err(LedgerError::Busy)),
        "an externally held lock must be reported as busy, got {outcome:?}"
    );
    assert!(
        elapsed >= LOCK_DEADLINE - Duration::from_millis(200),
        "a busy lock must be waited out for close to the full deadline, took {elapsed:?}"
    );
}

/// Proves the exact mechanism `entry::mod::shutdown` relies on: cancelling the
/// token mid-wait bails out promptly rather than waiting out the full
/// `LOCK_DEADLINE`, because `PrivateStore::wait_for` checks
/// `cancel.is_cancelled()` on every poll rather than only once at the start.
#[test]
fn cancelling_mid_wait_bails_out_well_under_the_lock_deadline() {
    let scratch = ScratchDir::new("cancel-append");
    let home = home(&scratch.root());
    let _held = futures_executor::block_on(hold_lock_externally(&home));

    let mut store = futures_executor::block_on(Store::open(&home)).expect("the ledger can open");
    let event = generation('C', 1);
    let cancel = CancelToken::new();

    let waking = cancel.clone();
    let waker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        waking.cancel();
    });

    let started = Instant::now();
    let outcome = futures_executor::block_on(store.append_event(&event, &clock(), &timer(), &cancel));
    let elapsed = started.elapsed();
    waker.join().expect("the waking thread does not panic");

    assert!(
        matches!(outcome, Err(LedgerError::Cancelled)),
        "a cancelled wait must surface as cancelled, got {outcome:?}"
    );
    assert!(
        elapsed < LOCK_DEADLINE / 2,
        "cancellation must bail out well under the {LOCK_DEADLINE:?} deadline, took {elapsed:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(100),
        "the wait must have actually been cancelled mid-flight rather than winning a race, took {elapsed:?}"
    );
}

/// Shutdown only ever cancels the publisher's own token; `Store::load` must be
/// bounded by the same mechanism for any caller still reading the ledger when
/// the process is asked to stop.
#[test]
fn cancelling_mid_wait_also_bounds_load() {
    let scratch = ScratchDir::new("cancel-load");
    let home = home(&scratch.root());

    {
        let mut seeding = futures_executor::block_on(Store::open(&home)).expect("the ledger can open");
        futures_executor::block_on(seeding.append_event(&generation('D', 1), &clock(), &timer(), &CancelToken::new()))
            .expect("seeding the ledger with no contention succeeds");
    }

    let _held = futures_executor::block_on(hold_lock_externally(&home));
    let mut store = futures_executor::block_on(Store::open(&home)).expect("the ledger can open");
    let cancel = CancelToken::new();

    let waking = cancel.clone();
    let waker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        waking.cancel();
    });

    let started = Instant::now();
    let outcome = futures_executor::block_on(store.load(&clock(), &timer(), &cancel));
    let elapsed = started.elapsed();
    waker.join().expect("the waking thread does not panic");

    assert!(
        matches!(outcome, Err(LedgerError::Cancelled)),
        "a cancelled wait must surface as cancelled, got {outcome:?}"
    );
    assert!(
        elapsed < LOCK_DEADLINE / 2,
        "cancellation must bail out well under the {LOCK_DEADLINE:?} deadline, took {elapsed:?}"
    );
}

/// After the external holder releases the lock, a retry with the same event
/// succeeds and the fact that was staged for retry is not lost.
#[test]
fn a_retry_after_the_external_lock_releases_succeeds_and_keeps_the_fact() {
    let scratch = ScratchDir::new("retry");
    let home = home(&scratch.root());
    let held = futures_executor::block_on(hold_lock_externally(&home));

    let mut store = futures_executor::block_on(Store::open(&home)).expect("the ledger can open");
    let event = generation('E', 42);

    let cancel = CancelToken::new();
    let waking = cancel.clone();
    let waker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        waking.cancel();
    });
    let first = futures_executor::block_on(store.append_event(&event, &clock(), &timer(), &cancel));
    waker.join().expect("the waking thread does not panic");
    assert!(
        matches!(first, Err(LedgerError::Cancelled)),
        "the first attempt must fail while the lock is held, got {first:?}"
    );

    held.unlock();
    drop(held);

    let retry = futures_executor::block_on(store.append_event(&event, &clock(), &timer(), &CancelToken::new()))
        .expect("the retry succeeds once the lock is free");
    assert_eq!(
        retry,
        AppendOutcome::Appended,
        "the retried fact must actually be written, not silently dropped"
    );

    let mut reopened = futures_executor::block_on(Store::open(&home)).expect("the ledger can be reopened");
    let loaded = futures_executor::block_on(reopened.load(&clock(), &timer(), &CancelToken::new()))
        .expect("the ledger reads back without contention");
    let ProfileEvent::Generation(fact) = event;
    assert_eq!(
        loaded.facts,
        vec![fact],
        "the fact that survived the retry must be the only record"
    );
}
