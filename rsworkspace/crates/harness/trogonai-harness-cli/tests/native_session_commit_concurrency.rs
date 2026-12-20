//! Concurrent commits must preserve history and the shared session index.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/observed_private_dir.rs"]
mod observed_private_dir;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_executor::block_on;
use observed_private_dir::{ObservedDir, Observer};
use serde_json::{Value, json};
use std::io::Write;
use trogonai_harness_host::memory::SequentialEntropy;
use trogonai_harness_host::{CancelToken, Clock, Timer, Tracer};
use trogonai_harness_host_native::clock::{BlockingTimer, SystemClock};
use trogonai_harness_host_native::open_private_dir;
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::event_log::{Event, HistoryTurnCommitted};
use trogonai_harness_session::latest_pointer::{read_latest_pointer, read_pending_latest_session_id};
use trogonai_harness_session::latest_publish::{HeldCommitWait, latest_cache_lifecycle};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::log_markers::{EVENTS_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_session::summary_index::{SessionIndex, read_index, write_index};
use trogonai_harness_session::summary_scan::initial_index_effect;
use trogonai_harness_session::writable::{SessionHost, WritableSession};
use trogonai_harness_types::{HistoryTurn, InterruptedHistoryTurn, ModelId, SessionId, UnixMillis, UserTurn};

const WAIT: Duration = Duration::from_secs(15);

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap())
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: SequentialEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        Self {
            clock: Arc::new(SystemClock::new()),
            timer: Arc::new(BlockingTimer),
            entropy: SequentialEntropy::new(),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }
    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
    fn wait(&self) -> HeldCommitWait {
        HeldCommitWait {
            within: Options::default().commit_lock_deadline,
            clock: self.clock.clone(),
            timer: self.timer.clone(),
            cancel: self.cancel.clone(),
        }
    }
}

fn id(label: &str) -> SessionId {
    SessionId::new(format!("native-{label}")).unwrap()
}

fn workspace(home: &Path, label: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(&home.join(format!("work-{label}")).to_string_lossy()).unwrap()
}

fn turn(label: &str, number: usize) -> HistoryTurn {
    HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(UserTurn::new(format!(
        "publication {label} {number}"
    )))))
}

fn event(label: &str, number: usize) -> Event {
    Event::HistoryTurnCommitted(HistoryTurnCommitted {
        conversation_language: Default::default(),
        total_input_tokens: 0,
        total_output_tokens: 0,
        work_id: None,
        turn: turn(label, number),
    })
}

fn control(home: &Path, label: &str, phase: &str) -> PathBuf {
    home.join(format!("{label}-{phase}.internal.trogonai.md"))
}

fn publish(home: &Path, label: &str, phase: &str, value: Value) {
    let target = control(home, label, phase);
    let pending = target.with_extension("pending");
    fs::write(&pending, value.to_string()).unwrap();
    fs::rename(pending, target).unwrap();
}

fn await_control(home: &Path, label: &str, phase: &str) {
    let deadline = Instant::now() + WAIT;
    while !control(home, label, phase).exists() {
        assert!(
            Instant::now() < deadline,
            "worker control {label}/{phase} did not arrive"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn append(session: &mut WritableSession, label: &str, number: usize, host: &Harness) {
    block_on(session.append_event(
        event(label, number),
        UnixMillis::new(number as i64 * 10),
        FailedTailDisposition::RetryExpectedTail,
        &Options::default(),
        &host.host(),
    ))
    .expect("the real session append commits");
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn native_publication_worker() {
    let Some(home) = std::env::var_os("TROGONAI_AGENT_SESSION_PUBLICATION_HOME").map(PathBuf::from) else {
        return;
    };
    let label = std::env::var("TROGONAI_AGENT_SESSION_PUBLICATION_LABEL").unwrap();
    assert!(matches!(label.as_str(), "a" | "b"));
    let refuses = std::env::var("TROGONAI_AGENT_SESSION_PUBLICATION_REFUSAL").is_ok_and(|v| v == "yes");
    let observer = Observer::new(control(&home, &label, "receipts"), control(&home, &label, "release"));
    let native = open_private_dir(&home).unwrap();
    let observed = ObservedDir::wrap(native, observer.clone());
    let root = block_on(SessionsRoot::from_home(observed.as_ref(), &home, OpenMode::Writable)).unwrap();
    let store = SessionStore::new(root, workspace(&home, &label), Arc::new(Settings));
    let host = Harness::new();
    assert_eq!(Options::default().commit_lock_deadline, Duration::from_secs(2));
    let state = DurableSessionState::new(
        id(&label),
        workspace(&home, &label),
        UnixMillis::new(1),
        DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
    );
    // Root sessions start in the conversation format now; this worker drives
    // the event-log format, whose commits carry the latest pointer along.
    let lifecycle = latest_cache_lifecycle(&store, initial_index_effect(&state), host.wait()).unwrap();
    let mut session = block_on(store.root().start_writable_session_with_lifecycle(
        state,
        &Options::default(),
        Some(Box::new(lifecycle)),
        &host.host(),
    ))
    .unwrap();
    publish(&home, &label, "ready", json!({"ready":true}));
    await_control(&home, &label, "go");
    observer.activate(label == "a");
    if refuses {
        let before = session.position();
        let before_log = fs::read(
            home.join(".trogonai-agent/sessions")
                .join(id(&label).as_str())
                .join(EVENTS_FILE),
        )
        .unwrap();
        let before_latest = block_on(read_latest_pointer(
            store.root().sessions().unwrap(),
            &workspace(&home, &label),
        ))
        .unwrap();
        let started = Instant::now();
        let error = block_on(session.append_event(
            event(&label, 1),
            UnixMillis::new(10),
            FailedTailDisposition::RetryExpectedTail,
            &Options::default(),
            &host.host(),
        ))
        .expect_err("the held native latest boundary refuses after its deadline");
        assert!(
            matches!(error, trogonai_harness_session::writable::commit::CommitError::Lifecycle(ref e) if e.name() == "CommitLockBusy")
        );
        let waited = started.elapsed();
        assert!(waited >= Duration::from_secs(2));
        assert_eq!(session.position(), before);
        assert!(session.state().history.is_empty());
        assert_eq!(
            fs::read(
                home.join(".trogonai-agent/sessions")
                    .join(id(&label).as_str())
                    .join(EVENTS_FILE)
            )
            .unwrap(),
            before_log
        );
        assert_eq!(
            block_on(read_latest_pointer(
                store.root().sessions().unwrap(),
                &workspace(&home, &label)
            ))
            .unwrap(),
            before_latest
        );
        observer.note("commit-refused", "");
        publish(
            &home,
            &label,
            "refused",
            json!({"error":"CommitLockBusy","waited_ns":waited.as_nanos(),"log_and_position_unchanged":true}),
        );
        await_control(&home, &label, "retry");
    }
    append(&mut session, &label, 1, &host);
    observer.note("first-committed", "");
    publish(
        &home,
        &label,
        "committed",
        json!({"history_len":session.state().history.len()}),
    );
    if label == "a" {
        await_control(&home, &label, "third");
        append(&mut session, &label, 2, &host);
        observer.note("third-committed", "");
        publish(
            &home,
            &label,
            "third-committed",
            json!({"history_len":session.state().history.len()}),
        );
    }
}

struct Worker {
    child: Child,
    stderr: PathBuf,
    home: PathBuf,
    label: String,
}

impl Worker {
    fn start(home: &Path, label: &str, refusal: bool) -> Self {
        let stderr = control(home, label, "stderr");
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "native_publication_worker", "--nocapture"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("RUST_BACKTRACE", "1")
            .env("TROGONAI_AGENT_SESSION_PUBLICATION_HOME", home)
            .env("TROGONAI_AGENT_SESSION_PUBLICATION_LABEL", label)
            .env(
                "TROGONAI_AGENT_SESSION_PUBLICATION_REFUSAL",
                if refusal { "yes" } else { "no" },
            )
            .stdout(Stdio::from(fs::File::create(control(home, label, "stdout")).unwrap()))
            .stderr(Stdio::from(fs::File::create(&stderr).unwrap()))
            .spawn()
            .unwrap();
        Self {
            child,
            stderr,
            home: home.to_owned(),
            label: label.to_owned(),
        }
    }
    fn until(&mut self, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !condition() {
            if let Some(status) = self.child.try_wait().unwrap() {
                publish(
                    &self.home,
                    &self.label,
                    "exit",
                    json!({"status":status.to_string(),"code":status.code(),"success":status.success(),"cleanup":false}),
                );
                panic!(
                    "worker exited before its phase: {}",
                    fs::read_to_string(&self.stderr).unwrap()
                );
            }
            assert!(
                Instant::now() < deadline,
                "worker phase deadline: {}",
                fs::read_to_string(&self.stderr).unwrap()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn succeeds(&mut self) {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                publish(
                    &self.home,
                    &self.label,
                    "exit",
                    json!({"status":status.to_string(),"code":status.code(),"success":status.success(),"cleanup":false}),
                );
                assert!(
                    status.success(),
                    "worker {status}: {}",
                    fs::read_to_string(&self.stderr).unwrap()
                );
                return;
            }
            assert!(Instant::now() < deadline, "worker did not exit");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        if let Ok(status) = self.child.wait() {
            let value =
                json!({"status":status.to_string(),"code":status.code(),"success":status.success(),"cleanup":true});
            let _ = fs::write(control(&self.home, &self.label, "cleanup-exit"), value.to_string());
        }
    }
}

fn receipts(home: &Path, label: &str) -> Vec<Value> {
    fs::read_to_string(control(home, label, "receipts"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn has_event(home: &Path, label: &str, event: &str) -> bool {
    receipts(home, label).iter().any(|v| v["event"] == event)
}

fn fresh_readback(home: &Path, counts: [usize; 2]) {
    let host = Harness::new();
    let native = open_private_dir(home).unwrap();
    let root = block_on(SessionsRoot::from_home(native.as_ref(), home, OpenMode::ReadOnly)).unwrap();
    for (label, count) in ["a", "b"].into_iter().zip(counts) {
        let store = SessionStore::new(root.clone(), workspace(home, label), Arc::new(Settings));
        let state = block_on(store.load_read_only(&id(label), &ResumeOptions::default(), &host.host())).unwrap();
        let expected: Vec<_> = (1..=count).map(|n| turn(label, n)).collect();
        assert_eq!(state.history.turns(), expected.as_slice());
        let latest = block_on(read_latest_pointer(root.sessions().unwrap(), &workspace(home, label)))
            .unwrap()
            .unwrap();
        assert_eq!(latest.session_id, id(label));
        assert_eq!(latest.updated_at, state.updated_at);
        assert_eq!(
            block_on(read_pending_latest_session_id(
                root.sessions().unwrap(),
                &workspace(home, label)
            ))
            .unwrap(),
            None
        );
        let index = block_on(read_index(root.sessions().unwrap())).unwrap();
        let rows: Vec<_> = index.summaries().iter().filter(|s| s.id == id(label)).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].history_len, count);
    }
}

fn driver_receipt(home: &Path, started: Instant, phase: &str) {
    let value = json!({"event":phase,"clock":"driver-local","pid":std::process::id(),"elapsed_ns":started.elapsed().as_nanos()});
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("driver-receipts.internal.trogonai.md"))
        .unwrap();
    file.write_all(format!("{value}\n").as_bytes()).unwrap();
}

/// Where the session evidence is kept: the scratch directory Bazel names, since
/// a test there starts in a read-only tree, or else the checkout.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "Bazel names the test's scratch directory through the process environment, which this test crate has no injected `Environment` to carry"
    )
)]
fn evidence_root() -> PathBuf {
    std::env::var_os("TEST_TMPDIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(4).unwrap().into(),
        PathBuf::from,
    )
}

fn scenario(refusal: bool) {
    let root = evidence_root();
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let home = root.join(".trogonai/analysis/native-session-publication").join(format!(
        "{}-{stamp}-{}",
        if refusal { "refusal" } else { "success" },
        std::process::id()
    ));
    fs::create_dir_all(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    for label in ["a", "b"] {
        fs::create_dir(home.join(format!("work-{label}"))).unwrap();
    }
    let native = open_private_dir(&home).unwrap();
    let initial_root = block_on(SessionsRoot::from_home(native.as_ref(), &home, OpenMode::Writable)).unwrap();
    block_on(write_index(initial_root.sessions().unwrap(), &SessionIndex::default())).unwrap();
    drop(initial_root);
    let started = Instant::now();
    let mut a = Worker::start(&home, "a", false);
    a.until(|| control(&home, "a", "ready").exists());
    driver_receipt(&home, started, "owner-ready");
    let mut b = Worker::start(&home, "b", refusal);
    b.until(|| control(&home, "b", "ready").exists());
    driver_receipt(&home, started, "contender-ready");
    publish(&home, "a", "go", json!(true));
    a.until(|| has_event(&home, "a", "sync-held"));
    driver_receipt(&home, started, "owner-sync-held");
    publish(&home, "b", "go", json!(true));
    b.until(|| has_event(&home, "b", "lock-busy"));
    driver_receipt(&home, started, "contender-lock-busy");
    if refusal {
        b.until(|| control(&home, "b", "refused").exists());
        driver_receipt(&home, started, "contender-refused");
        let value: Value = serde_json::from_slice(&fs::read(control(&home, "b", "refused")).unwrap()).unwrap();
        assert_eq!(value["error"], "CommitLockBusy");
        assert!(value["waited_ns"].as_u64().unwrap() >= 2_000_000_000);
        assert!(!control(&home, "a", "committed").exists());
    }
    driver_receipt(&home, started, "release-owner-sync");
    publish(&home, "a", "release", json!(true));
    a.until(|| control(&home, "a", "committed").exists());
    if refusal {
        publish(&home, "b", "retry", json!(true));
    }
    b.until(|| control(&home, "b", "committed").exists());
    b.succeeds();
    fresh_readback(&home, [1, 1]);
    driver_receipt(&home, started, "both-histories-read-back");
    publish(&home, "a", "third", json!(true));
    a.succeeds();
    fresh_readback(&home, [2, 1]);
    driver_receipt(&home, started, "third-append-read-back");
    for (label, minimum) in [("a", 2), ("b", 1)] {
        let text = fs::read_to_string(control(&home, label, "receipts")).unwrap();
        let records: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let acquired = records.iter().filter(|r| r["event"] == "lock-acquired").count();
        let released = records.iter().filter(|r| r["event"] == "lock-released").count();
        assert_eq!(acquired, released, "every actual native boundary is released");
        assert!(acquired >= minimum);
        assert!(
            records
                .windows(2)
                .all(|w| w[0]["elapsed_ns"].as_u64().unwrap() <= w[1]["elapsed_ns"].as_u64().unwrap())
        );
    }
}

#[test]
fn concurrent_native_commits_refuse_at_the_boundary_without_advancing_the_loser() {
    scenario(true);
}

#[test]
fn concurrent_native_commits_publish_both_histories_and_reacquire_the_boundary() {
    scenario(false);
}
