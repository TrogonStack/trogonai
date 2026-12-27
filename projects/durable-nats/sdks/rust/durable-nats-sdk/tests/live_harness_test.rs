#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

mod support;

use support::live_harness::{
    cleanup_existing_record, container_label, container_name, drain_capped, engine_resources,
    env_flag, list_consumers, list_streams, load_credentials, new_run_id, process_matches,
    read_run_record, redact_url, resolve_engine_binary, snapshot_account, snapshot_diff,
    snapshot_digest, stop_engine_record, terminate_pid, watchdog_main, write_run_record,
    AccountSnapshot, BrokerApi, BrokerConnector, Clock, CommandOutput, CommandRunner, CommandSpec,
    Credentials, HarnessDeps, HarnessOptions, LiveError, LiveHarness, LiveRunRecord,
    ProcessControl, ProcessSpawner, Profile, Signal, SpawnedProcess, StreamSnapshot, ANONYMOUS_ENV,
    BINARY_ENV, CONTAINER_PREFIX, CREDS_ENV, DOCKER_ENV, ENGINE_CONSUMER_PREFIX, ENGINE_KV_STREAM,
    ENGINE_STREAM, IMAGE_ENV, MAX_STREAMS, NATS_URL_ENV, REASON_BROKER_UNREACHABLE,
    REASON_CONTAINER_RUNTIME, REASON_ENGINE_BINARY, REASON_ISOLATION_CONFIG, RECORD_ENV,
    REQUIRED_ENV,
};

#[test]
#[ignore = "internal live child"]
fn live_harness_child_process() {
    let Ok(mode) = std::env::var("DURABLE_RUST_LIVE_CHILD_MODE") else {
        return;
    };
    let ready = std::env::var("DURABLE_RUST_LIVE_CHILD_READY").ok();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async move {
        let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
            return;
        };
        if let Some(ready) = ready {
            let record_copy = PathBuf::from(format!("{ready}.record"));
            fs::write(&record_copy, serde_json::to_vec(live.record()).unwrap()).unwrap();
            fs::write(ready, live.record_path.display().to_string()).unwrap();
        }
        match mode.as_str() {
            "panic" => panic!("deliberate live child panic"),
            "sleep" => loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
            },
            _ => {
                live.close().await.unwrap();
            }
        }
    });
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

type CommandHandler = dyn Fn(&CommandSpec) -> io::Result<CommandOutput> + Send + Sync;
type BrokerHandler = dyn Fn(&str, Value) -> Result<Value, String> + Send + Sync;

impl TestDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "durable-rust-harness-{label}-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn success(stdout: &str) -> io::Result<CommandOutput> {
    Ok(CommandOutput {
        status: Some(0),
        stdout: stdout.to_owned(),
        stderr: String::new(),
        timed_out: false,
        truncated: false,
    })
}

fn failure(stderr: &str) -> io::Result<CommandOutput> {
    Ok(CommandOutput {
        status: Some(1),
        stdout: String::new(),
        stderr: stderr.to_owned(),
        timed_out: false,
        truncated: false,
    })
}

struct FakeCommands {
    calls: Mutex<Vec<CommandSpec>>,
    handler: Arc<CommandHandler>,
}

impl FakeCommands {
    fn new(
        handler: impl Fn(&CommandSpec) -> io::Result<CommandOutput> + Send + Sync + 'static,
    ) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            handler: Arc::new(handler),
        }
    }

    fn calls(&self) -> Vec<CommandSpec> {
        self.calls.lock().unwrap().clone()
    }
}

impl CommandRunner for FakeCommands {
    fn run(&self, spec: &CommandSpec) -> io::Result<CommandOutput> {
        self.calls.lock().unwrap().push(spec.clone());
        (self.handler)(spec)
    }
}

#[derive(Debug)]
struct FakeClock {
    now: AtomicU64,
    monotonic: AtomicU64,
}

impl FakeClock {
    fn new(now: u64) -> Self {
        Self {
            now: AtomicU64::new(now),
            monotonic: AtomicU64::new(0),
        }
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }

    fn monotonic_ms(&self) -> u64 {
        self.monotonic.load(Ordering::SeqCst)
    }

    fn sleep_ms(&self, milliseconds: u64) {
        self.monotonic.fetch_add(milliseconds, Ordering::SeqCst);
    }
}

#[derive(Debug)]
struct FakeProcess {
    alive: Mutex<BTreeMap<u32, bool>>,
    commands: Mutex<BTreeMap<u32, String>>,
    signals: Mutex<Vec<(u32, Signal)>>,
    exit_on_term: AtomicBool,
    exit_on_kill: AtomicBool,
}

impl FakeProcess {
    fn new() -> Self {
        Self {
            alive: Mutex::new(BTreeMap::new()),
            commands: Mutex::new(BTreeMap::new()),
            signals: Mutex::new(Vec::new()),
            exit_on_term: AtomicBool::new(true),
            exit_on_kill: AtomicBool::new(true),
        }
    }

    fn set(&self, pid: u32, alive: bool, command: &str) {
        self.alive.lock().unwrap().insert(pid, alive);
        self.commands
            .lock()
            .unwrap()
            .insert(pid, command.to_owned());
    }

    fn signals(&self) -> Vec<(u32, Signal)> {
        self.signals.lock().unwrap().clone()
    }
}

impl ProcessControl for FakeProcess {
    fn alive(&self, pid: u32) -> bool {
        *self.alive.lock().unwrap().get(&pid).unwrap_or(&false)
    }

    fn command(&self, pid: u32) -> String {
        self.commands
            .lock()
            .unwrap()
            .get(&pid)
            .cloned()
            .unwrap_or_default()
    }

    fn signal_group(&self, pgid: u32, signal: Signal) -> io::Result<()> {
        self.signals.lock().unwrap().push((pgid, signal));
        let exit = match signal {
            Signal::Terminate => self.exit_on_term.load(Ordering::SeqCst),
            Signal::Kill => self.exit_on_kill.load(Ordering::SeqCst),
        };
        if exit {
            for alive in self.alive.lock().unwrap().values_mut() {
                *alive = false;
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
struct FakeBroker {
    handler: Arc<BrokerHandler>,
}

impl FakeBroker {
    fn new(handler: impl Fn(&str, Value) -> Result<Value, String> + Send + Sync + 'static) -> Self {
        Self {
            handler: Arc::new(handler),
        }
    }
}

#[async_trait]
impl BrokerApi for FakeBroker {
    async fn request(&self, subject: &str, payload: Value) -> Result<Value, String> {
        (self.handler)(subject, payload)
    }
}

#[derive(Clone)]
enum ConnectBehavior {
    Error(String),
    Broker(FakeBroker),
}

#[derive(Clone)]
struct FakeConnector {
    behavior: Arc<Mutex<ConnectBehavior>>,
}

impl FakeConnector {
    fn new(behavior: ConnectBehavior) -> Self {
        Self {
            behavior: Arc::new(Mutex::new(behavior)),
        }
    }
}

#[async_trait]
impl BrokerConnector for FakeConnector {
    async fn connect(
        &self,
        _url: &str,
        _credentials: Option<&Credentials>,
    ) -> Result<Box<dyn BrokerApi>, String> {
        match self.behavior.lock().unwrap().clone() {
            ConnectBehavior::Error(error) => Err(error),
            ConnectBehavior::Broker(broker) => Ok(Box::new(broker)),
        }
    }
}

#[derive(Default)]
struct FakeSpawner {
    engine_args: Mutex<Vec<Vec<String>>>,
    watchdog_pid: Mutex<Option<u32>>,
    watchdog_child: Mutex<Option<tokio::process::Child>>,
}

impl FakeSpawner {
    fn with_watchdog_child(child: tokio::process::Child) -> Self {
        Self {
            watchdog_child: Mutex::new(Some(child)),
            ..Self::default()
        }
    }
}

impl ProcessSpawner for FakeSpawner {
    fn spawn_engine(
        &self,
        _binary: &Path,
        args: &[String],
        _cwd: &Path,
        _log_path: &Path,
    ) -> io::Result<SpawnedProcess> {
        self.engine_args.lock().unwrap().push(args.to_vec());
        Ok(SpawnedProcess {
            pid: 4242,
            pgid: 4242,
            child: None,
        })
    }

    fn spawn_watchdog(
        &self,
        _record_path: &Path,
        _parent_pid: u32,
        _log_path: &Path,
        _env: &BTreeMap<String, String>,
    ) -> io::Result<SpawnedProcess> {
        let pid = *self.watchdog_pid.lock().unwrap();
        Ok(SpawnedProcess {
            pid: pid.unwrap_or(4343),
            pgid: pid.unwrap_or(4343),
            child: self.watchdog_child.lock().unwrap().take(),
        })
    }
}

/// Spawns engines the way a stolen port would break them: the first engine
/// finds its port held by another listener and exits, the second one starts.
struct StolenPortSpawner {
    inner: FakeSpawner,
    thief: Mutex<Vec<std::net::TcpListener>>,
}

impl ProcessSpawner for StolenPortSpawner {
    fn spawn_engine(
        &self,
        binary: &Path,
        args: &[String],
        cwd: &Path,
        log_path: &Path,
    ) -> io::Result<SpawnedProcess> {
        let first = self.inner.engine_args.lock().unwrap().is_empty();
        self.inner.spawn_engine(binary, args, cwd, log_path)?;
        let script = if first {
            let address = args.iter().skip_while(|arg| *arg != "--http-addr").nth(1);
            self.thief
                .lock()
                .unwrap()
                .push(std::net::TcpListener::bind(address.unwrap())?);
            "echo 'address already in use' >&2; exit 1".to_owned()
        } else {
            format!(
                "echo 'Server started. NATS transport + Connect-RPC HTTP on x.' >> '{}'; exec sleep 30",
                log_path.display()
            )
        };
        let child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .kill_on_drop(true)
            .spawn()?;
        let pid = child.id().unwrap();
        Ok(SpawnedProcess {
            pid,
            pgid: pid,
            child: Some(child),
        })
    }

    fn spawn_watchdog(
        &self,
        record_path: &Path,
        parent_pid: u32,
        log_path: &Path,
        env: &BTreeMap<String, String>,
    ) -> io::Result<SpawnedProcess> {
        self.inner
            .spawn_watchdog(record_path, parent_pid, log_path, env)
    }
}

fn env(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn broker_info_handler(subject: &str, _payload: Value) -> Result<Value, String> {
    if subject == "$JS.API.INFO" {
        Ok(json!({}))
    } else if subject == "$JS.API.STREAM.NAMES" {
        Ok(json!({"total": 0, "streams": []}))
    } else {
        Ok(json!({}))
    }
}

fn fake_deps(
    commands: Arc<FakeCommands>,
    clock: Arc<FakeClock>,
    process: Arc<FakeProcess>,
    broker: Arc<FakeConnector>,
    spawner: Arc<FakeSpawner>,
) -> HarnessDeps {
    HarnessDeps {
        commands,
        clock,
        process,
        broker,
        spawner,
    }
}

fn disposable_record(run_id: &str) -> LiveRunRecord {
    LiveRunRecord {
        run_id: run_id.to_owned(),
        profile: Profile::Disposable,
        parent_pid: 999_999,
        container_name: Some(container_name(run_id)),
        container_id: Some("container-id-123".to_owned()),
        binary: "/bin/engine".to_owned(),
        http_addr: Some("127.0.0.1:8080".to_owned()),
        nats_url: Some("nats://127.0.0.1:4222".to_owned()),
        phase: "ready".to_owned(),
        watchdog_pid: Some(4343),
        ..LiveRunRecord::default()
    }
}

fn stream_info(name: &str, subjects: &[&str], messages: u64) -> Value {
    let last_seq = if messages == 0 { 0 } else { messages };
    json!({
        "config": {"name": name, "subjects": subjects},
        "state": {
            "messages": messages,
            "bytes": 0,
            "first_seq": if messages == 0 { 0 } else { 1 },
            "last_seq": last_seq,
            "consumer_count": 0,
            "num_subjects": subjects.len(),
            "num_deleted": 0
        }
    })
}

fn empty_consumer_names() -> Value {
    json!({"total": 0, "consumers": []})
}

#[test]
fn run_id_uniqueness_and_name_and_label_format() {
    let mut ids = BTreeSet::new();
    for random in 0..10_000 {
        let run_id = new_run_id(1_700_000_000_000, 42, random);
        assert!(
            run_id
                .chars()
                .all(|character| character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || character == '-'),
            "unexpected run id {run_id}"
        );
        assert!(run_id.len() <= 80);
        ids.insert(run_id);
    }
    assert_eq!(ids.len(), 10_000);
    let run_id = "0123abcd-2a-0000000000000001";
    assert_eq!(
        container_name(run_id),
        format!("durable-rust-live-{run_id}")
    );
    assert_eq!(
        container_label(run_id),
        format!("durable-rust-live-run={run_id}")
    );
}

#[test]
fn record_contents_are_written_atomically_and_read_back() {
    let directory = TestDir::new("record");
    let path = directory.path().join("record.json");
    let record = LiveRunRecord {
        run_id: "run-record".to_owned(),
        profile: Profile::Existing,
        parent_pid: 123,
        created_at_ms: 456,
        container_name: Some("durable-rust-live-run-record".to_owned()),
        container_id: Some("abc123".to_owned()),
        engine_pid: Some(42),
        engine_pgid: Some(42),
        http_addr: Some("127.0.0.1:8080".to_owned()),
        binary: "/bin/engine".to_owned(),
        nats_url: Some("nats://127.0.0.1:4222".to_owned()),
        broker_port: Some(4222),
        before_streams: vec!["FOREIGN".to_owned()],
        before_consumers: BTreeMap::from([("FOREIGN".to_owned(), vec!["c".to_owned()])]),
        before_digest: "digest".to_owned(),
        broker_resources: vec!["stream WORKFLOW".to_owned()],
        broker_resources_removed: vec!["stream WORKFLOW".to_owned()],
        credentials_source: Some("anonymous".to_owned()),
        engine_enabled: true,
        phase: "ready".to_owned(),
        cleanup_complete: false,
        cleanup_attempts: 1,
        record_directory_owned: true,
        run_directory: Some(directory.path().display().to_string()),
        watchdog_pid: Some(99),
        probe_stream: None,
    };
    write_run_record(&path, &record).unwrap();
    assert_eq!(read_run_record(&path), Some(record));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let temporary_files: Vec<_> = fs::read_dir(directory.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(temporary_files.is_empty());
}

#[test]
fn missing_and_non_executable_engine_binary_are_distinguished() {
    let directory = TestDir::new("binary");
    let binary = directory.path().join("durable-nats");
    let missing = env(&[(BINARY_ENV, binary.to_str().unwrap())]);
    assert_eq!(
        resolve_engine_binary(&missing).unwrap_err(),
        LiveError::Prerequisite(REASON_ENGINE_BINARY.to_owned())
    );
    let directory_path = env(&[(BINARY_ENV, directory.path().to_str().unwrap())]);
    assert_eq!(
        resolve_engine_binary(&directory_path).unwrap_err(),
        LiveError::Prerequisite(REASON_ENGINE_BINARY.to_owned())
    );
    fs::write(&binary, b"#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            resolve_engine_binary(&missing).unwrap_err(),
            LiveError::Prerequisite(REASON_ENGINE_BINARY.to_owned())
        );
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        resolve_engine_binary(&missing).unwrap(),
        fs::canonicalize(&binary).unwrap()
    );
}

#[test]
fn credentials_are_read_by_path_and_never_rendered() {
    let directory = TestDir::new("credentials");
    let path = directory.path().join("credentials.json");
    let secret = "do-not-print-this-token";
    fs::write(&path, format!(r#"{{"token":"{secret}"}}"#)).unwrap();
    let credentials = load_credentials("nats://127.0.0.1:4222", path.to_str())
        .unwrap()
        .unwrap();
    assert_eq!(credentials.token.as_deref(), Some(secret));
    let rendered = format!("{credentials:?}");
    assert!(!rendered.contains(secret));
    assert!(rendered.contains("<redacted>"));
    assert_eq!(
        redact_url("nats://user:password@example.com:4222"),
        "nats://example.com:4222"
    );
}

#[test]
fn engine_resource_detection_covers_fixed_names_subjects_and_consumers() {
    let mut snapshot = AccountSnapshot::default();
    snapshot.streams.insert(
        ENGINE_STREAM.to_owned(),
        StreamSnapshot {
            config: json!({"subjects": ["workflow.requests.1"]}),
            consumers: BTreeMap::from([(
                format!("{ENGINE_CONSUMER_PREFIX}0"),
                json!({"durable_name": format!("{ENGINE_CONSUMER_PREFIX}0")}),
            )]),
            ..StreamSnapshot::default()
        },
    );
    snapshot
        .streams
        .insert(ENGINE_KV_STREAM.to_owned(), StreamSnapshot::default());
    snapshot.streams.insert(
        "FOREIGN".to_owned(),
        StreamSnapshot {
            config: json!({"subjects": ["workflow.timeouts.1"]}),
            ..StreamSnapshot::default()
        },
    );
    let found = engine_resources(&snapshot);
    assert!(found.contains(&format!("stream {ENGINE_STREAM}")));
    assert!(found.contains(&format!("stream {ENGINE_KV_STREAM}")));
    assert!(found.contains(&"subjects on stream FOREIGN".to_owned()));
    assert!(found
        .iter()
        .any(|entry| entry.contains(&format!("consumer {ENGINE_CONSUMER_PREFIX}0"))));
}

#[test]
fn engine_resource_reporting_is_bounded() {
    let mut snapshot = AccountSnapshot::default();
    for index in 0..60 {
        snapshot.streams.insert(
            format!("S{index:03}"),
            StreamSnapshot {
                config: json!({"subjects": ["workflow.requests.x"]}),
                ..StreamSnapshot::default()
            },
        );
    }
    let found = engine_resources(&snapshot);
    assert_eq!(found.len(), 51);
    assert_eq!(found.last().unwrap(), "and 10 more engine resources");
}

#[tokio::test]
async fn snapshot_stream_and_consumer_bounds_hold_when_totals_are_understated() {
    let names: Vec<String> = (0..=MAX_STREAMS)
        .map(|index| format!("S{index:03}"))
        .collect();
    let streams = names.clone();
    let broker = FakeBroker::new(move |subject, payload| {
        assert_eq!(subject, "$JS.API.STREAM.NAMES");
        let offset = payload.get("offset").and_then(Value::as_u64).unwrap_or(0);
        if offset == 0 {
            Ok(json!({"total": 1, "streams": streams}))
        } else {
            Ok(json!({"total": 1, "streams": []}))
        }
    });
    let error = list_streams(&broker).await.unwrap_err();
    assert!(error.reason().contains("more than"));

    let consumers: Vec<String> = (0..=500).map(|index| format!("C{index:03}")).collect();
    let broker = FakeBroker::new(move |subject, _payload| {
        assert_eq!(subject, "$JS.API.CONSUMER.NAMES.S");
        Ok(json!({"total": 1, "consumers": consumers}))
    });
    let error = list_consumers(&broker, "S").await.unwrap_err();
    assert!(error.reason().contains("more than"));
}

#[tokio::test]
async fn snapshot_stream_and_consumer_total_bounds_are_enforced() {
    let broker = FakeBroker::new(|subject, _payload| {
        assert_eq!(subject, "$JS.API.STREAM.NAMES");
        Ok(json!({"total": 501, "streams": []}))
    });
    assert!(list_streams(&broker)
        .await
        .unwrap_err()
        .reason()
        .contains("exceeds"));

    let broker = FakeBroker::new(|subject, _payload| {
        assert_eq!(subject, "$JS.API.CONSUMER.NAMES.S");
        Ok(json!({"total": 501, "consumers": []}))
    });
    assert!(list_consumers(&broker, "S")
        .await
        .unwrap_err()
        .reason()
        .contains("exceeds"));
}

#[test]
fn broker_response_bound_is_enforced() {
    let mut payload = br#"{"data":""#.to_vec();
    payload.resize(8 * 1024 * 1024 + 1, b' ');
    payload.extend_from_slice(br#""}"#);
    assert!(support::live_harness::decode_broker_payload(&payload).is_err());
    assert!(support::live_harness::decode_broker_payload(br#"{"ok":true}"#).is_ok());
}

#[tokio::test]
async fn snapshot_message_bounds_are_enforced() {
    let broker = FakeBroker::new(|subject, _payload| match subject {
        "$JS.API.STREAM.NAMES" => Ok(json!({"total": 1, "streams": ["S"]})),
        "$JS.API.STREAM.INFO.S" => Ok(stream_info("S", &["s"], 10_001)),
        "$JS.API.CONSUMER.NAMES.S" => Ok(empty_consumer_names()),
        _ => Ok(json!({})),
    });
    let error = snapshot_account(&broker).await.unwrap_err();
    assert!(error.reason().contains("exceeds the snapshot bound"));
}

#[tokio::test]
async fn snapshot_total_message_bound_is_enforced() {
    let c_reads = Arc::new(AtomicU64::new(0));
    let broker_reads = c_reads.clone();
    let broker = FakeBroker::new(move |subject, payload| match subject {
        "$JS.API.STREAM.NAMES" => {
            let offset = payload.get("offset").and_then(Value::as_u64).unwrap_or(0);
            if offset == 0 {
                Ok(json!({"total": 3, "streams": ["A", "B", "C"]}))
            } else {
                Ok(json!({"total": 3, "streams": []}))
            }
        }
        "$JS.API.STREAM.INFO.A" => Ok(stream_info("A", &["a"], 10_000)),
        "$JS.API.STREAM.INFO.B" => Ok(stream_info("B", &["b"], 10_000)),
        "$JS.API.STREAM.INFO.C" => Ok(stream_info("C", &["c"], 10_000)),
        "$JS.API.CONSUMER.NAMES.A" | "$JS.API.CONSUMER.NAMES.B" | "$JS.API.CONSUMER.NAMES.C" => {
            Ok(empty_consumer_names())
        }
        "$JS.API.STREAM.MSG.GET.C" => {
            broker_reads.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"message": {"data": "eA=="}}))
        }
        subject if subject.starts_with("$JS.API.STREAM.MSG.GET.") => {
            Ok(json!({"message": {"data": "eA=="}}))
        }
        _ => Ok(json!({})),
    });
    let error = snapshot_account(&broker).await.unwrap_err();
    assert!(error.reason().contains("exceeds the snapshot bound"));
    assert_eq!(c_reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn consumer_listing_follows_an_understated_total() {
    let broker = FakeBroker::new(|subject, payload| {
        assert_eq!(subject, "$JS.API.CONSUMER.NAMES.S");
        let offset = payload.get("offset").and_then(Value::as_u64).unwrap_or(0);
        match offset {
            0 => Ok(json!({"total": 1, "consumers": ["A"]})),
            1 => Ok(json!({"total": 1, "consumers": ["B"]})),
            _ => Ok(json!({"total": 1, "consumers": []})),
        }
    });
    assert_eq!(
        list_consumers(&broker, "S").await.unwrap(),
        vec!["A".to_owned(), "B".to_owned()]
    );
}

#[tokio::test]
async fn snapshot_message_range_rejects_an_inverted_sequence() {
    let broker = FakeBroker::new(|subject, _payload| match subject {
        "$JS.API.STREAM.NAMES" => Ok(json!({"total": 1, "streams": ["S"]})),
        "$JS.API.STREAM.INFO.S" => Ok(json!({
            "config": {"name": "S", "subjects": ["s"]},
            "state": {"messages": 1, "first_seq": 5, "last_seq": 4}
        })),
        "$JS.API.CONSUMER.NAMES.S" => Ok(empty_consumer_names()),
        _ => Ok(json!({})),
    });
    let error = snapshot_account(&broker).await.unwrap_err();
    assert!(error.reason().contains("inverted message range"));
}

#[tokio::test]
async fn snapshot_rejects_a_message_count_above_its_sequence_range() {
    let broker = FakeBroker::new(|subject, _payload| match subject {
        "$JS.API.STREAM.NAMES" => Ok(json!({"total": 1, "streams": ["S"]})),
        "$JS.API.STREAM.INFO.S" => Ok(json!({
            "config": {"name": "S", "subjects": ["s"]},
            "state": {"messages": 5, "first_seq": 1, "last_seq": 1}
        })),
        "$JS.API.CONSUMER.NAMES.S" => Ok(empty_consumer_names()),
        _ => Ok(json!({})),
    });
    let error = snapshot_account(&broker).await.unwrap_err();
    assert!(error
        .reason()
        .contains("message count exceeds sequence range"));
}

#[tokio::test]
async fn snapshot_reads_messages_when_the_broker_understates_count() {
    let broker = FakeBroker::new(|subject, _payload| match subject {
        "$JS.API.STREAM.NAMES" => Ok(json!({"total": 1, "streams": ["S"]})),
        "$JS.API.STREAM.INFO.S" => Ok(json!({
            "config": {"name": "S", "subjects": ["s"]},
            "state": {"messages": 0, "first_seq": 1, "last_seq": 1}
        })),
        "$JS.API.CONSUMER.NAMES.S" => Ok(empty_consumer_names()),
        "$JS.API.STREAM.MSG.GET.S" => Ok(json!({"message": {"data": "eA=="}})),
        _ => Ok(json!({})),
    });
    let snapshot = snapshot_account(&broker).await.unwrap();
    assert_eq!(snapshot.streams["S"].messages.len(), 1);
}

#[test]
fn snapshot_diff_names_changes_without_values() {
    let mut before = AccountSnapshot::default();
    before.streams.insert(
        "FOREIGN".to_owned(),
        StreamSnapshot {
            messages: vec![json!({"secret": "before"})],
            ..StreamSnapshot::default()
        },
    );
    let mut after = before.clone();
    after
        .streams
        .insert("ADDED".to_owned(), StreamSnapshot::default());
    after
        .streams
        .get_mut("FOREIGN")
        .unwrap()
        .messages
        .push(json!({"secret": "after"}));
    let diff = snapshot_diff(&before, &after);
    assert!(diff.contains("streams added=ADDED removed="));
    assert!(diff.contains("stream FOREIGN changed"));
    assert!(!diff.contains("secret"));
    assert!(!diff.contains("before"));
    assert!(!diff.contains("after"));
    assert_ne!(snapshot_digest(&before), snapshot_digest(&after));
}

#[test]
fn process_ownership_requires_binary_and_marker() {
    let process = FakeProcess::new();
    process.set(
        42,
        true,
        "/bin/engine connect-serve --nats-url nats://127.0.0.1:4222 --http-addr 127.0.0.1:8080",
    );
    assert!(process_matches(
        42,
        "/bin/engine",
        "127.0.0.1:8080",
        &process
    ));
    assert!(!process_matches(
        42,
        "/bin/other",
        "127.0.0.1:8080",
        &process
    ));
    assert!(!process_matches(
        42,
        "/bin/engine",
        "127.0.0.1:9090",
        &process
    ));
    process.set(43, true, "/bin/engine --http-addr 127.0.0.1:8080");
    assert!(!process_matches(
        43,
        "/bin/engine",
        "127.0.0.1:8080",
        &process
    ));

    let mut record = disposable_record("process-owner");
    record.engine_pid = Some(42);
    record.binary = "/bin/engine".to_owned();
    record.http_addr = Some("127.0.0.1:8080".to_owned());
    let commands = Arc::new(FakeCommands::new(|_| success("")));
    let clock = Arc::new(FakeClock::new(0));
    let process = Arc::new(FakeProcess::new());
    process.set(42, true, "/bin/foreign --http-addr 127.0.0.1:8080");
    let deps = fake_deps(
        commands,
        clock,
        process.clone(),
        Arc::new(FakeConnector::new(ConnectBehavior::Error(
            "unused".to_owned(),
        ))),
        Arc::new(FakeSpawner::default()),
    );
    stop_engine_record(&record, &deps).unwrap();
    assert!(process.signals().is_empty());
}

#[test]
fn engine_termination_escalates_when_terminate_is_ignored() {
    let process = Arc::new(FakeProcess::new());
    process.set(42, true, "engine");
    process.exit_on_term.store(false, Ordering::SeqCst);
    process.exit_on_kill.store(true, Ordering::SeqCst);
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        process.clone(),
        Arc::new(FakeConnector::new(ConnectBehavior::Error(
            "unused".to_owned(),
        ))),
        Arc::new(FakeSpawner::default()),
    );
    terminate_pid(42, 42, &deps).unwrap();
    assert_eq!(
        process.signals(),
        vec![(42, Signal::Terminate), (42, Signal::Kill)]
    );
}

#[test]
fn engine_termination_stops_after_plain_terminate() {
    let process = Arc::new(FakeProcess::new());
    process.set(42, true, "engine");
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        process.clone(),
        Arc::new(FakeConnector::new(ConnectBehavior::Error(
            "unused".to_owned(),
        ))),
        Arc::new(FakeSpawner::default()),
    );
    terminate_pid(42, 42, &deps).unwrap();
    assert_eq!(process.signals(), vec![(42, Signal::Terminate)]);
}

#[test]
fn engine_termination_fails_when_the_process_survives_sigkill() {
    let process = Arc::new(FakeProcess::new());
    process.set(42, true, "engine");
    process.exit_on_term.store(false, Ordering::SeqCst);
    process.exit_on_kill.store(false, Ordering::SeqCst);
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        process,
        Arc::new(FakeConnector::new(ConnectBehavior::Error(
            "unused".to_owned(),
        ))),
        Arc::new(FakeSpawner::default()),
    );
    assert!(terminate_pid(42, 42, &deps).is_err());
}

#[test]
fn command_output_is_bounded_and_timeouts_are_reported() {
    let runner = support::live_harness::BoundedCommandRunner;
    let output = runner
        .run(&CommandSpec::new(
            "sh",
            ["-c", "head -c 200000 /dev/zero | tr '\\0' x"],
            Duration::from_secs(5),
        ))
        .unwrap();
    assert!(output.success());
    assert!(output.truncated);
    assert_eq!(
        output.stdout.len(),
        support::live_harness::MAX_COMMAND_OUTPUT_BYTES
    );

    let output = runner
        .run(&CommandSpec::new(
            "sh",
            ["-c", "sleep 5"],
            Duration::from_millis(50),
        ))
        .unwrap();
    assert!(output.timed_out);
    assert!(!output.success());
}

// A single read can return more than the space left under the cap, so the cap
// has to clip inside that read rather than only between reads.
#[test]
fn drained_output_stops_at_the_cap_inside_a_single_read() {
    let (kept, truncated) = drain_capped(&b"0123456789"[..], 3);
    assert_eq!(kept, b"012");
    assert!(truncated);
}

#[test]
fn required_flag_reads_only_the_documented_value() {
    let values = env(&[(REQUIRED_ENV, "1")]);
    assert!(env_flag(&values, REQUIRED_ENV));
    let values = env(&[(REQUIRED_ENV, "0")]);
    assert!(!env_flag(&values, REQUIRED_ENV));
}

#[derive(Debug)]
struct DockerState {
    name: String,
    run_id: String,
    id: String,
    created: bool,
    removed: bool,
    fail_remove: bool,
    pre_create_record: Option<LiveRunRecord>,
}

impl DockerState {
    fn new(run_id: &str) -> Self {
        Self {
            name: container_name(run_id),
            run_id: run_id.to_owned(),
            id: "container-id-123".to_owned(),
            created: false,
            removed: false,
            fail_remove: false,
            pre_create_record: None,
        }
    }
}

fn fake_docker(state: Arc<Mutex<DockerState>>, record_path: PathBuf) -> FakeCommands {
    FakeCommands::new(move |spec| {
        let args = &spec.args;
        match args.first().map(String::as_str) {
            Some("info") => success("27.0\n"),
            Some("run") => {
                let mut state = state.lock().unwrap();
                state.created = true;
                state.pre_create_record = read_run_record(&record_path);
                success(&format!("{}\n", state.id))
            }
            Some("port") => success("127.0.0.1:45678\n"),
            Some("inspect") => {
                let state = state.lock().unwrap();
                if state.removed {
                    return failure("Error: No such object");
                }
                let named = args.iter().any(|argument| argument == &state.name);
                let by_id = args.iter().any(|argument| argument == &state.id);
                if named {
                    success(&format!(
                        "{}\t/{}\t{}\n",
                        state.id, state.name, state.run_id
                    ))
                } else if by_id {
                    success(&format!("{}\n", state.id))
                } else {
                    failure("Error: No such object")
                }
            }
            Some("rm") => {
                let mut state = state.lock().unwrap();
                if state.fail_remove {
                    failure("remove failed")
                } else {
                    state.removed = true;
                    success("")
                }
            }
            Some("stop") => success(""),
            Some("start") => success(""),
            _ => failure("unexpected docker command"),
        }
    })
}

fn disposable_test_deps(
    docker: Arc<Mutex<DockerState>>,
    record_path: PathBuf,
    spawner: Arc<FakeSpawner>,
) -> HarnessDeps {
    fake_deps(
        Arc::new(fake_docker(docker, record_path)),
        Arc::new(FakeClock::new(1_700_000_000_000)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(
            FakeBroker::new(broker_info_handler),
        ))),
        spawner,
    )
}

#[tokio::test]
async fn record_contents_and_update_order_are_pinned() {
    let directory = TestDir::new("record-order");
    let run_id = "record-order";
    let record_path = directory.path().join(format!("{run_id}.json"));
    let docker = Arc::new(Mutex::new(DockerState::new(run_id)));
    let deps = disposable_test_deps(
        docker.clone(),
        record_path.clone(),
        Arc::new(FakeSpawner::default()),
    );
    let options = HarnessOptions {
        env: env(&[(RECORD_ENV, directory.path().to_str().unwrap())]),
        run_id: Some(run_id.to_owned()),
        record_path: None,
        extra_args: Vec::new(),
        engine: false,
        deps,
    };
    let live = LiveHarness::start(options).await.unwrap().unwrap();
    let record = live.record().clone();
    assert_eq!(record.run_id, run_id);
    assert_eq!(record.profile, Profile::Disposable);
    assert_eq!(record.parent_pid, std::process::id());
    assert_eq!(record.created_at_ms, 1_700_000_000_000);
    assert_eq!(record.container_name, Some(container_name(run_id)));
    assert_eq!(record.container_id.as_deref(), Some("container-id-123"));
    assert_eq!(record.broker_port, Some(45678));
    assert_eq!(record.nats_url.as_deref(), Some("nats://127.0.0.1:45678"));
    assert!(!record.engine_enabled);
    assert_eq!(record.phase, "ready");
    assert_eq!(record.watchdog_pid, Some(4343));
    let before_create = docker.lock().unwrap().pre_create_record.clone().unwrap();
    assert_eq!(before_create.container_id, None);
    assert_eq!(before_create.phase, "creating-broker");
    assert_eq!(
        before_create.container_name.as_deref(),
        Some(container_name(run_id).as_str())
    );
    live.close().await.unwrap();
    let cleaned = read_run_record(&record_path).unwrap();
    assert!(cleaned.cleanup_complete);
    assert!(record_path.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn engine_start_recovers_when_its_port_is_taken() {
    let directory = TestDir::new("stolen-port");
    let run_id = "stolen-port";
    let record_path = directory.path().join(format!("{run_id}.json"));
    let docker = Arc::new(Mutex::new(DockerState::new(run_id)));
    let spawner = Arc::new(StolenPortSpawner {
        inner: FakeSpawner::default(),
        thief: Mutex::new(Vec::new()),
    });
    let mut deps = disposable_test_deps(docker, record_path, Arc::new(FakeSpawner::default()));
    deps.spawner = spawner.clone();
    // The child processes need real time to exit or write their readiness banner.
    deps.clock = Arc::new(support::live_harness::SystemClock::default());
    let options = HarnessOptions {
        env: env(&[(RECORD_ENV, directory.path().to_str().unwrap())]),
        run_id: Some(run_id.to_owned()),
        record_path: None,
        extra_args: Vec::new(),
        engine: false,
        deps,
    };
    let mut live = LiveHarness::start(options).await.unwrap().unwrap();
    live.start_engine().await.unwrap();
    let attempts = spawner.inner.engine_args.lock().unwrap().clone();
    assert_eq!(attempts.len(), 2);
    let address = |args: &Vec<String>| {
        args.iter()
            .skip_while(|arg| *arg != "--http-addr")
            .nth(1)
            .cloned()
            .unwrap()
    };
    assert_ne!(address(&attempts[0]), address(&attempts[1]));
    assert_eq!(live.http_addr(), address(&attempts[1]));
    live.stop_engine().await.unwrap();
    live.close().await.unwrap();
}

#[tokio::test]
async fn configured_docker_cli_and_broker_image_are_used() {
    let directory = TestDir::new("docker-image");
    let record_path = directory.path().join("record.json");
    let run_id = "docker-image";
    let docker = Arc::new(Mutex::new(DockerState::new(run_id)));
    let commands = Arc::new(fake_docker(docker, record_path.clone()));
    let deps = fake_deps(
        commands.clone(),
        Arc::new(FakeClock::new(1_700_000_000_000)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(
            FakeBroker::new(broker_info_handler),
        ))),
        Arc::new(FakeSpawner::default()),
    );
    let options = HarnessOptions {
        env: env(&[
            (DOCKER_ENV, "/custom/docker"),
            (IMAGE_ENV, "custom/nats:test"),
        ]),
        run_id: Some(run_id.to_owned()),
        record_path: Some(record_path),
        extra_args: Vec::new(),
        engine: false,
        deps,
    };
    let live = LiveHarness::start(options).await.unwrap().unwrap();
    live.close().await.unwrap();
    let calls = commands.calls();
    assert!(calls.iter().any(|call| call.program == "/custom/docker"));
    assert!(calls.iter().any(|call| {
        call.args.first().map(String::as_str) == Some("run")
            && call
                .args
                .iter()
                .any(|argument| argument == "custom/nats:test")
            && call
                .args
                .iter()
                .any(|argument| argument == &container_name(run_id))
            && call
                .args
                .iter()
                .any(|argument| argument == &container_label(run_id))
    }));
}

#[tokio::test]
async fn finished_cleanup_removes_the_run_directory_it_created() {
    let run_id = format!("owned-dir-{}", std::process::id());
    let docker = Arc::new(Mutex::new(DockerState::new(&run_id)));
    let deps = disposable_test_deps(docker, PathBuf::new(), Arc::new(FakeSpawner::default()));
    let options = HarnessOptions {
        env: BTreeMap::new(),
        run_id: Some(run_id),
        record_path: None,
        extra_args: Vec::new(),
        engine: false,
        deps,
    };
    let live = LiveHarness::start(options).await.unwrap().unwrap();
    let directory = live.record_path.parent().unwrap().to_path_buf();
    assert!(directory.exists());
    live.close().await.unwrap();
    assert!(!directory.exists());
}

#[tokio::test]
async fn failed_cleanup_keeps_the_run_directory() {
    let run_id = format!("failed-dir-{}", std::process::id());
    let docker = Arc::new(Mutex::new(DockerState::new(&run_id)));
    docker.lock().unwrap().fail_remove = true;
    let deps = disposable_test_deps(docker, PathBuf::new(), Arc::new(FakeSpawner::default()));
    let options = HarnessOptions {
        env: BTreeMap::new(),
        run_id: Some(run_id),
        record_path: None,
        extra_args: Vec::new(),
        engine: false,
        deps,
    };
    let live = LiveHarness::start(options).await.unwrap().unwrap();
    let directory = live.record_path.parent().unwrap().to_path_buf();
    let error = live.close().await.unwrap_err();
    assert!(error.reason().contains("removal failed"));
    assert!(directory.exists());
    let record = read_run_record(&directory.join(format!(
        "{}.json",
        directory
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_start_matches(CONTAINER_PREFIX)
    )))
    .unwrap();
    assert!(!record.cleanup_complete);
    let _ = fs::remove_dir_all(&directory);
}

#[tokio::test]
async fn failed_cleanup_keeps_the_watchdog_child() {
    let run_id = format!("failed-watchdog-{}", std::process::id());
    let child = tokio::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let watchdog_pid = child.id().unwrap();
    let spawner = Arc::new(FakeSpawner::with_watchdog_child(child));
    let docker = Arc::new(Mutex::new(DockerState::new(&run_id)));
    docker.lock().unwrap().fail_remove = true;
    let deps = disposable_test_deps(docker, PathBuf::new(), spawner);
    let options = HarnessOptions {
        env: BTreeMap::new(),
        run_id: Some(run_id),
        record_path: None,
        extra_args: Vec::new(),
        engine: false,
        deps,
    };
    let live = LiveHarness::start(options).await.unwrap().unwrap();
    let directory = live.record_path.parent().unwrap().to_path_buf();
    let error = live.close().await.unwrap_err();
    assert!(error.reason().contains("removal failed"));
    assert!(!process_is_gone(watchdog_pid));
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &watchdog_pid.to_string()])
        .status();
    let _ = fs::remove_dir_all(&directory);
}

#[tokio::test]
async fn clean_close_kills_a_watchdog_that_does_not_exit() {
    let directory = TestDir::new("watchdog-reap");
    let record_path = directory.path().join("record.json");
    let run_id = "watchdog-reap";
    let child = tokio::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let watchdog_pid = child.id().unwrap();
    let spawner = Arc::new(FakeSpawner::with_watchdog_child(child));
    let docker = Arc::new(Mutex::new(DockerState::new(run_id)));
    let deps = disposable_test_deps(docker, record_path.clone(), spawner);
    let options = HarnessOptions {
        env: BTreeMap::new(),
        run_id: Some(run_id.to_owned()),
        record_path: Some(record_path),
        extra_args: Vec::new(),
        engine: false,
        deps,
    };
    let live = LiveHarness::start(options).await.unwrap().unwrap();
    live.close().await.unwrap();
    assert!(process_is_gone(watchdog_pid));
}

fn missing_binary_options(required: bool, record_path: PathBuf, run_id: &str) -> HarnessOptions {
    let mut entries = BTreeMap::new();
    entries.insert(
        BINARY_ENV.to_owned(),
        "/definitely/missing/durable-nats".to_owned(),
    );
    if required {
        entries.insert(REQUIRED_ENV.to_owned(), "1".to_owned());
    }
    HarnessOptions {
        env: entries,
        run_id: Some(run_id.to_owned()),
        record_path: Some(record_path),
        extra_args: Vec::new(),
        engine: true,
        deps: HarnessDeps::default(),
    }
}

#[tokio::test]
async fn required_mode_uses_the_same_reason_for_skip_and_fail() {
    let skip_dir = TestDir::new("skip-reason");
    let skip = LiveHarness::start(missing_binary_options(
        false,
        skip_dir.path().join("record.json"),
        "skip-reason",
    ))
    .await
    .unwrap();
    assert!(skip.is_none());

    let required_dir = TestDir::new("required-reason");
    let error = LiveHarness::start(missing_binary_options(
        true,
        required_dir.path().join("record.json"),
        "required-reason",
    ))
    .await
    .unwrap_err();
    assert_eq!(
        error,
        LiveError::Prerequisite(REASON_ENGINE_BINARY.to_owned())
    );
}

#[tokio::test]
async fn missing_engine_binary_in_the_existing_profile_fails_or_skips() {
    let mut entries = env(&[
        (NATS_URL_ENV, "nats://127.0.0.1:4999"),
        (ANONYMOUS_ENV, "1"),
        (BINARY_ENV, "/definitely/missing/durable-nats"),
    ]);
    let skip_dir = TestDir::new("existing-missing-binary-skip");
    let options = HarnessOptions {
        env: entries.clone(),
        run_id: Some("existing-missing-binary-skip".to_owned()),
        record_path: Some(skip_dir.path().join("record.json")),
        extra_args: Vec::new(),
        engine: true,
        deps: HarnessDeps::default(),
    };
    assert!(LiveHarness::start(options).await.unwrap().is_none());

    entries.insert(REQUIRED_ENV.to_owned(), "1".to_owned());
    let required_dir = TestDir::new("existing-missing-binary-required");
    let options = HarnessOptions {
        env: entries,
        run_id: Some("existing-missing-binary-required".to_owned()),
        record_path: Some(required_dir.path().join("record.json")),
        extra_args: Vec::new(),
        engine: true,
        deps: HarnessDeps::default(),
    };
    let error = LiveHarness::start(options).await.unwrap_err();
    assert_eq!(
        error,
        LiveError::Prerequisite(REASON_ENGINE_BINARY.to_owned())
    );
}

#[tokio::test]
async fn broker_only_existing_close_does_not_touch_the_account() {
    let calls = Arc::new(AtomicU64::new(0));
    let broker_calls = calls.clone();
    let broker = FakeBroker::new(move |subject, _payload| {
        assert_eq!(subject, "$JS.API.INFO");
        broker_calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!({}))
    });
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(broker))),
        Arc::new(FakeSpawner::default()),
    );
    let directory = TestDir::new("broker-only-existing");
    let options = HarnessOptions {
        env: env(&[(NATS_URL_ENV, "nats://127.0.0.1:4222")]),
        run_id: Some("broker-only-existing".to_owned()),
        record_path: Some(directory.path().join("record.json")),
        extra_args: Vec::new(),
        engine: false,
        deps,
    };
    let live = LiveHarness::start(options).await.unwrap().unwrap();
    assert!(!live.record().engine_enabled);
    live.close().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn missing_container_runtime_fails_or_skips_with_its_reason() {
    let executable = std::env::current_exe().unwrap();
    let mut entries = env(&[
        (BINARY_ENV, executable.to_str().unwrap()),
        (REQUIRED_ENV, "1"),
    ]);
    let commands = Arc::new(FakeCommands::new(|_| {
        Err(io::Error::new(io::ErrorKind::NotFound, "no docker"))
    }));
    let deps = fake_deps(
        commands,
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Error(
            "unused".to_owned(),
        ))),
        Arc::new(FakeSpawner::default()),
    );
    let options = HarnessOptions {
        env: std::mem::take(&mut entries),
        run_id: Some("docker-missing".to_owned()),
        record_path: Some(std::env::temp_dir().join("durable-docker-missing.json")),
        extra_args: Vec::new(),
        engine: true,
        deps,
    };
    let error = LiveHarness::start(options).await.unwrap_err();
    assert_eq!(
        error,
        LiveError::Prerequisite(REASON_CONTAINER_RUNTIME.to_owned())
    );
    let _ = fs::remove_file(std::env::temp_dir().join("durable-docker-missing.json"));
}

#[tokio::test]
async fn empty_docker_info_is_unavailable() {
    let executable = std::env::current_exe().unwrap();
    let entries = env(&[
        (BINARY_ENV, executable.to_str().unwrap()),
        (REQUIRED_ENV, "1"),
    ]);
    let commands = Arc::new(FakeCommands::new(|_| success("")));
    let deps = fake_deps(
        commands,
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Error(
            "unused".to_owned(),
        ))),
        Arc::new(FakeSpawner::default()),
    );
    let directory = TestDir::new("empty-docker-info");
    let options = HarnessOptions {
        env: entries,
        run_id: Some("empty-docker-info".to_owned()),
        record_path: Some(directory.path().join("record.json")),
        extra_args: Vec::new(),
        engine: true,
        deps,
    };
    let error = LiveHarness::start(options).await.unwrap_err();
    assert_eq!(
        error,
        LiveError::Prerequisite(REASON_CONTAINER_RUNTIME.to_owned())
    );
}

#[tokio::test]
async fn unreachable_broker_fails_or_skips_with_its_reason() {
    let executable = std::env::current_exe().unwrap();
    let entries = env(&[
        (BINARY_ENV, executable.to_str().unwrap()),
        (NATS_URL_ENV, "nats://127.0.0.1:4999"),
        (ANONYMOUS_ENV, "1"),
        (REQUIRED_ENV, "1"),
    ]);
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Error(
            "connection refused".to_owned(),
        ))),
        Arc::new(FakeSpawner::default()),
    );
    let directory = TestDir::new("unreachable");
    let options = HarnessOptions {
        env: entries,
        run_id: Some("unreachable".to_owned()),
        record_path: Some(directory.path().join("record.json")),
        extra_args: Vec::new(),
        engine: true,
        deps,
    };
    let error = LiveHarness::start(options).await.unwrap_err();
    assert_eq!(
        error,
        LiveError::Prerequisite(REASON_BROKER_UNREACHABLE.to_owned())
    );
}

#[tokio::test]
async fn missing_existing_broker_isolation_configuration_fails_or_skips() {
    let executable = std::env::current_exe().unwrap();
    let entries = env(&[
        (BINARY_ENV, executable.to_str().unwrap()),
        (NATS_URL_ENV, "nats://127.0.0.1:4999"),
        (REQUIRED_ENV, "1"),
    ]);
    let directory = TestDir::new("isolation-config");
    let options = HarnessOptions {
        env: entries,
        run_id: Some("isolation-config".to_owned()),
        record_path: Some(directory.path().join("record.json")),
        extra_args: Vec::new(),
        engine: true,
        deps: HarnessDeps::default(),
    };
    let error = LiveHarness::start(options).await.unwrap_err();
    assert_eq!(
        error,
        LiveError::Prerequisite(REASON_ISOLATION_CONFIG.to_owned())
    );
}

#[tokio::test]
async fn pre_existing_engine_resources_are_refused_before_engine_start() {
    let executable = std::env::current_exe().unwrap();
    let entries = env(&[
        (BINARY_ENV, executable.to_str().unwrap()),
        (NATS_URL_ENV, "nats://127.0.0.1:4999"),
        (ANONYMOUS_ENV, "1"),
        (REQUIRED_ENV, "1"),
    ]);
    let broker = FakeBroker::new(|subject, payload| match subject {
        "$JS.API.STREAM.NAMES" => {
            let offset = payload.get("offset").and_then(Value::as_u64).unwrap_or(0);
            if offset == 0 {
                Ok(json!({"total": 1, "streams": [ENGINE_STREAM]}))
            } else {
                Ok(json!({"total": 1, "streams": []}))
            }
        }
        "$JS.API.STREAM.INFO.WORKFLOW" => Ok(stream_info(ENGINE_STREAM, &[], 0)),
        "$JS.API.CONSUMER.NAMES.WORKFLOW" => Ok(empty_consumer_names()),
        _ => Ok(json!({})),
    });
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(broker))),
        Arc::new(FakeSpawner::default()),
    );
    let directory = TestDir::new("preexisting");
    let options = HarnessOptions {
        env: entries,
        run_id: Some("preexisting".to_owned()),
        record_path: Some(directory.path().join("record.json")),
        extra_args: Vec::new(),
        engine: true,
        deps,
    };
    let error = LiveHarness::start(options).await.unwrap_err();
    assert!(error
        .reason()
        .contains("already has engine resources (stream WORKFLOW)"));
}

#[derive(Clone, Default)]
struct FakeNatsState {
    inner: Arc<Mutex<FakeNatsStateInner>>,
}

#[derive(Default)]
struct FakeNatsStateInner {
    snapshot: AccountSnapshot,
    deleted: Vec<String>,
    requests: Vec<String>,
}

impl FakeNatsState {
    fn new(snapshot: AccountSnapshot) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FakeNatsStateInner {
                snapshot,
                ..FakeNatsStateInner::default()
            })),
        }
    }

    fn snapshot(&self) -> AccountSnapshot {
        self.inner.lock().unwrap().snapshot.clone()
    }

    fn deleted(&self) -> Vec<String> {
        self.inner.lock().unwrap().deleted.clone()
    }

    fn broker(&self) -> FakeBroker {
        let state = self.clone();
        FakeBroker::new(move |subject, payload| state.handle(subject, payload))
    }

    fn handle(&self, subject: &str, payload: Value) -> Result<Value, String> {
        let mut inner = self.inner.lock().unwrap();
        inner.requests.push(subject.to_owned());
        if subject == "$JS.API.STREAM.NAMES" {
            let names: Vec<String> = inner.snapshot.streams.keys().cloned().collect();
            let offset = payload.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let page = if offset < names.len() {
                names[offset..].to_vec()
            } else {
                Vec::new()
            };
            return Ok(json!({"total": names.len(), "streams": page}));
        }
        if let Some(name) = subject.strip_prefix("$JS.API.STREAM.INFO.") {
            let Some(stream) = inner.snapshot.streams.get(name) else {
                return Ok(json!({"error": {"code": 404}}));
            };
            let state: serde_json::Map<String, Value> = stream
                .state
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            return Ok(json!({"config": stream.config, "state": state}));
        }
        if let Some(name) = subject.strip_prefix("$JS.API.CONSUMER.NAMES.") {
            let Some(stream) = inner.snapshot.streams.get(name) else {
                return Ok(json!({"error": {"code": 404}}));
            };
            let consumers: Vec<String> = stream.consumers.keys().cloned().collect();
            return Ok(json!({"total": consumers.len(), "consumers": consumers}));
        }
        if let Some(rest) = subject.strip_prefix("$JS.API.CONSUMER.INFO.") {
            let mut parts = rest.splitn(2, '.');
            let stream_name = parts.next().unwrap_or_default();
            let consumer_name = parts.next().unwrap_or_default();
            let Some(config) = inner
                .snapshot
                .streams
                .get(stream_name)
                .and_then(|stream| stream.consumers.get(consumer_name))
            else {
                return Ok(json!({"error": {"code": 404}}));
            };
            return Ok(json!({"config": config}));
        }
        if let Some(name) = subject.strip_prefix("$JS.API.STREAM.MSG.GET.") {
            let Some(stream) = inner.snapshot.streams.get(name) else {
                return Ok(json!({"error": {"code": 404}}));
            };
            let sequence = payload.get("seq").and_then(Value::as_u64).unwrap_or(0);
            let first = stream
                .state
                .get("first_seq")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            let index = sequence.saturating_sub(first) as usize;
            return match stream.messages.get(index) {
                Some(message) => Ok(json!({"message": message})),
                None => Ok(json!({"error": {"code": 404}})),
            };
        }
        if let Some(name) = subject.strip_prefix("$JS.API.STREAM.DELETE.") {
            if inner.snapshot.streams.remove(name).is_some() {
                inner.deleted.push(format!("stream {name}"));
                return Ok(json!({"success": true}));
            }
            return Ok(json!({"error": {"code": 404}}));
        }
        if let Some(rest) = subject.strip_prefix("$JS.API.CONSUMER.DELETE.") {
            let mut parts = rest.splitn(2, '.');
            let stream_name = parts.next().unwrap_or_default();
            let consumer_name = parts.next().unwrap_or_default();
            let removed = inner
                .snapshot
                .streams
                .get_mut(stream_name)
                .and_then(|stream| stream.consumers.remove(consumer_name))
                .is_some();
            if removed {
                inner
                    .deleted
                    .push(format!("consumer {consumer_name} on stream {stream_name}"));
                return Ok(json!({"success": true}));
            }
            return Ok(json!({"error": {"code": 404}}));
        }
        Err(format!("unexpected subject {subject}"))
    }
}

fn foreign_stream() -> StreamSnapshot {
    StreamSnapshot {
        config: json!({"name": "FOREIGN", "subjects": ["foreign.test"]}),
        state: BTreeMap::from([
            ("messages".to_owned(), json!(1)),
            ("bytes".to_owned(), json!(7)),
            ("first_seq".to_owned(), json!(1)),
            ("last_seq".to_owned(), json!(1)),
            ("consumer_count".to_owned(), json!(1)),
            ("num_subjects".to_owned(), json!(1)),
            ("num_deleted".to_owned(), json!(0)),
        ]),
        consumers: BTreeMap::from([(
            "foreign-consumer".to_owned(),
            json!({"durable_name": "foreign-consumer"}),
        )]),
        messages: vec![json!({"data": "a2VlcA=="})],
    }
}

fn snapshot_with(streams: &[(&str, StreamSnapshot)]) -> AccountSnapshot {
    AccountSnapshot {
        streams: streams
            .iter()
            .map(|(name, stream)| ((*name).to_owned(), stream.clone()))
            .collect(),
    }
}

fn existing_record(before: &AccountSnapshot) -> LiveRunRecord {
    LiveRunRecord {
        run_id: "existing-cleanup".to_owned(),
        profile: Profile::Existing,
        parent_pid: 999_999,
        before_streams: before.streams.keys().cloned().collect(),
        before_consumers: before
            .streams
            .iter()
            .map(|(name, stream)| (name.clone(), stream.consumers.keys().cloned().collect()))
            .collect(),
        before_digest: snapshot_digest(before),
        engine_enabled: true,
        phase: "ready".to_owned(),
        ..LiveRunRecord::default()
    }
}

#[tokio::test]
async fn existing_cleanup_removes_only_engine_resources_and_preserves_state() {
    let before = snapshot_with(&[("FOREIGN", foreign_stream())]);
    let after = snapshot_with(&[
        ("FOREIGN", foreign_stream()),
        (
            ENGINE_KV_STREAM,
            StreamSnapshot {
                config: json!({"name": ENGINE_KV_STREAM}),
                ..StreamSnapshot::default()
            },
        ),
        (
            ENGINE_STREAM,
            StreamSnapshot {
                config: json!({"name": ENGINE_STREAM}),
                consumers: BTreeMap::from([(
                    format!("{ENGINE_CONSUMER_PREFIX}0"),
                    json!({"durable_name": format!("{ENGINE_CONSUMER_PREFIX}0")}),
                )]),
                ..StreamSnapshot::default()
            },
        ),
    ]);
    let state = FakeNatsState::new(after);
    let mut record = existing_record(&before);
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(state.broker()))),
        Arc::new(FakeSpawner::default()),
    );
    cleanup_existing_record(
        &mut record,
        &env(&[(NATS_URL_ENV, "nats://127.0.0.1:4222")]),
        &deps,
    )
    .await
    .unwrap();
    assert_eq!(
        state.deleted(),
        vec![
            format!("stream {ENGINE_KV_STREAM}"),
            format!("stream {ENGINE_STREAM}")
        ]
    );
    assert_eq!(state.snapshot(), before);
    assert_eq!(record.broker_resources_removed, state.deleted());
}

#[tokio::test]
async fn existing_cleanup_detects_an_account_state_change() {
    let before = snapshot_with(&[("FOREIGN", foreign_stream())]);
    let mut after = snapshot_with(&[
        ("FOREIGN", foreign_stream()),
        (
            ENGINE_STREAM,
            StreamSnapshot {
                config: json!({"name": ENGINE_STREAM}),
                ..StreamSnapshot::default()
            },
        ),
    ]);
    after.streams.insert(
        "INTRUDER".to_owned(),
        StreamSnapshot {
            config: json!({"name": "INTRUDER", "subjects": ["intruder.test"]}),
            ..StreamSnapshot::default()
        },
    );
    let state = FakeNatsState::new(after);
    let mut record = existing_record(&before);
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(state.broker()))),
        Arc::new(FakeSpawner::default()),
    );
    let error = cleanup_existing_record(
        &mut record,
        &env(&[(NATS_URL_ENV, "nats://127.0.0.1:4222")]),
        &deps,
    )
    .await
    .unwrap_err();
    assert!(error.reason().contains("account snapshot differs"));
    assert_eq!(state.deleted(), vec![format!("stream {ENGINE_STREAM}")]);
}

#[tokio::test]
async fn existing_cleanup_skips_a_broker_only_record_even_with_a_snapshot() {
    let before = snapshot_with(&[("FOREIGN", foreign_stream())]);
    let mut record = existing_record(&before);
    record.engine_enabled = false;
    let calls = Arc::new(AtomicU64::new(0));
    let broker_calls = calls.clone();
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(
            FakeBroker::new(move |_subject, _payload| {
                broker_calls.fetch_add(1, Ordering::SeqCst);
                Err("broker-only cleanup must not connect".to_owned())
            }),
        ))),
        Arc::new(FakeSpawner::default()),
    );
    cleanup_existing_record(
        &mut record,
        &env(&[(NATS_URL_ENV, "nats://127.0.0.1:4222")]),
        &deps,
    )
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn existing_cleanup_leaves_a_preexisting_engine_stream() {
    let before = snapshot_with(&[(
        ENGINE_STREAM,
        StreamSnapshot {
            config: json!({"name": ENGINE_STREAM}),
            state: BTreeMap::from([
                ("messages".to_owned(), json!(0)),
                ("bytes".to_owned(), json!(0)),
                ("first_seq".to_owned(), json!(0)),
                ("last_seq".to_owned(), json!(0)),
                ("consumer_count".to_owned(), json!(0)),
                ("num_subjects".to_owned(), json!(0)),
                ("num_deleted".to_owned(), json!(0)),
            ]),
            ..StreamSnapshot::default()
        },
    )]);
    let state = FakeNatsState::new(before.clone());
    let mut record = existing_record(&before);
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(state.broker()))),
        Arc::new(FakeSpawner::default()),
    );
    cleanup_existing_record(
        &mut record,
        &env(&[(NATS_URL_ENV, "nats://127.0.0.1:4222")]),
        &deps,
    )
    .await
    .unwrap();
    assert!(state.deleted().is_empty());
    assert_eq!(state.snapshot(), before);
}

#[tokio::test]
async fn probe_cleanup_tolerates_a_missing_probe() {
    let before = snapshot_with(&[("FOREIGN", foreign_stream())]);
    let after = snapshot_with(&[
        ("FOREIGN", foreign_stream()),
        (
            ENGINE_STREAM,
            StreamSnapshot {
                config: json!({"name": ENGINE_STREAM}),
                ..StreamSnapshot::default()
            },
        ),
    ]);
    let state = FakeNatsState::new(after);
    let mut record = existing_record(&before);
    record.probe_stream = Some("durable-rust-live-probe-missing".to_owned());
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(state.broker()))),
        Arc::new(FakeSpawner::default()),
    );
    cleanup_existing_record(
        &mut record,
        &env(&[(NATS_URL_ENV, "nats://127.0.0.1:4222")]),
        &deps,
    )
    .await
    .unwrap();
    assert_eq!(state.snapshot(), before);
    assert_eq!(record.probe_stream, None);
}

#[tokio::test]
async fn probe_cleanup_removes_the_recorded_probe() {
    let before = snapshot_with(&[("FOREIGN", foreign_stream())]);
    let probe = "durable-rust-live-probe-existing";
    let after = snapshot_with(&[
        ("FOREIGN", foreign_stream()),
        (
            probe,
            StreamSnapshot {
                config: json!({"name": probe, "subjects": [format!("{probe}.probe")]}),
                ..StreamSnapshot::default()
            },
        ),
        (
            ENGINE_STREAM,
            StreamSnapshot {
                config: json!({"name": ENGINE_STREAM}),
                ..StreamSnapshot::default()
            },
        ),
    ]);
    let state = FakeNatsState::new(after);
    let mut record = existing_record(&before);
    record.probe_stream = Some(probe.to_owned());
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(state.broker()))),
        Arc::new(FakeSpawner::default()),
    );
    cleanup_existing_record(
        &mut record,
        &env(&[(NATS_URL_ENV, "nats://127.0.0.1:4222")]),
        &deps,
    )
    .await
    .unwrap();
    assert_eq!(state.snapshot(), before);
    assert!(state.deleted().contains(&format!("stream {probe}")));
}

#[test]
fn container_ownership_requires_exact_name_and_run_label() {
    let run_id = "ownership";
    let name = container_name(run_id);
    let label = container_label(run_id);
    let state = Arc::new(Mutex::new(DockerState::new(run_id)));
    let commands = Arc::new(fake_docker(state.clone(), PathBuf::new()));
    let docker = support::live_harness::Docker {
        cli: "docker".to_owned(),
        commands: commands.clone(),
    };
    assert!(docker.inspect_named(&name, run_id, None).unwrap().is_some());
    assert!(docker
        .inspect_named("wrong-name", run_id, None)
        .unwrap()
        .is_none());
    assert!(docker
        .inspect_named(&name, run_id, Some("wrong-id"))
        .unwrap()
        .is_none());
    state.lock().unwrap().run_id = "someone-else".to_owned();
    assert!(docker.inspect_named(&name, run_id, None).unwrap().is_none());
    assert!(label.contains(run_id));
}

#[test]
fn container_ownership_rejects_a_mismatched_inspected_name() {
    let run_id = "name-mismatch";
    let name = container_name(run_id);
    let commands =
        FakeCommands::new(move |_| success(&format!("container-id\t/{name}\t{run_id}\n")));
    let docker = support::live_harness::Docker {
        cli: "docker".to_owned(),
        commands: Arc::new(commands),
    };
    assert!(docker
        .inspect_named("a-different-name", run_id, None)
        .unwrap()
        .is_none());
}

#[test]
fn remove_owned_container_leaves_a_foreign_container() {
    let run_id = "foreign";
    let name = container_name(run_id);
    let state = Arc::new(Mutex::new(DockerState::new(run_id)));
    let commands = Arc::new(fake_docker(state.clone(), PathBuf::new()));
    let docker = support::live_harness::Docker {
        cli: "docker".to_owned(),
        commands: commands.clone(),
    };
    state.lock().unwrap().run_id = "someone-else".to_owned();
    let removed = docker
        .remove_owned(&name, run_id, Some("container-id-123"), &FakeClock::new(0))
        .unwrap();
    assert!(!removed);
    assert!(!state.lock().unwrap().removed);
}

#[test]
fn stop_and_start_broker_require_ownership() {
    let run_id = "stop-start";
    let name = container_name(run_id);
    let state = Arc::new(Mutex::new(DockerState::new(run_id)));
    let commands = Arc::new(fake_docker(state.clone(), PathBuf::new()));
    let docker = support::live_harness::Docker {
        cli: "docker".to_owned(),
        commands: commands.clone(),
    };
    state.lock().unwrap().run_id = "someone-else".to_owned();
    assert!(docker.stop_owned(&name, run_id, None).is_err());
    assert!(docker.start_owned(&name, run_id, None).is_err());
    let calls = commands.calls();
    assert!(!calls.iter().any(|call| matches!(
        call.args.first().map(String::as_str),
        Some("stop") | Some("start")
    )));
}

fn watchdog_test_deps(
    docker: Arc<Mutex<DockerState>>,
    record_path: PathBuf,
    process: Arc<FakeProcess>,
) -> HarnessDeps {
    fake_deps(
        Arc::new(fake_docker(docker, record_path)),
        Arc::new(FakeClock::new(0)),
        process,
        Arc::new(FakeConnector::new(ConnectBehavior::Error(
            "unused".to_owned(),
        ))),
        Arc::new(FakeSpawner::default()),
    )
}

#[tokio::test]
async fn watchdog_exits_when_parent_is_alive_and_cleanup_is_complete() {
    let directory = TestDir::new("watchdog-clean");
    let record_path = directory.path().join("record.json");
    let mut record = disposable_record("watchdog-clean");
    record.cleanup_complete = true;
    record.phase = "cleaned".to_owned();
    write_run_record(&record_path, &record).unwrap();
    let process = Arc::new(FakeProcess::new());
    process.set(1234, true, "parent");
    let deps = watchdog_test_deps(
        Arc::new(Mutex::new(DockerState::new("watchdog-clean"))),
        record_path.clone(),
        process,
    );
    let status = watchdog_main(record_path.clone(), 1234, deps, BTreeMap::new()).await;
    assert_eq!(status, 0);
    assert_eq!(read_run_record(&record_path), Some(record));
}

#[tokio::test]
async fn watchdog_waits_for_parent_exit_before_cleanup() {
    let directory = TestDir::new("watchdog-parent-alive");
    let record_path = directory.path().join("record.json");
    let run_id = "watchdog-parent-alive";
    let mut record = disposable_record(run_id);
    record.parent_pid = 4242;
    write_run_record(&record_path, &record).unwrap();
    let docker = Arc::new(Mutex::new(DockerState::new(run_id)));
    let process = Arc::new(FakeProcess::new());
    process.set(4242, true, "parent");
    let deps = watchdog_test_deps(docker.clone(), record_path.clone(), process);
    let task_record_path = record_path.clone();
    let task =
        tokio::spawn(
            async move { watchdog_main(task_record_path, 4242, deps, BTreeMap::new()).await },
        );
    tokio::time::sleep(Duration::from_millis(50)).await;
    task.abort();
    let _ = task.await;
    assert_eq!(read_run_record(&record_path), Some(record));
    assert!(!docker.lock().unwrap().removed);
}

#[tokio::test]
async fn watchdog_cleans_when_the_parent_is_gone_and_keeps_a_configured_record() {
    let directory = TestDir::new("watchdog-parent-gone");
    let record_path = directory.path().join("record.json");
    let run_id = "watchdog-parent-gone";
    let mut record = disposable_record(run_id);
    record.parent_pid = 4242;
    write_run_record(&record_path, &record).unwrap();
    let process = Arc::new(FakeProcess::new());
    let deps = watchdog_test_deps(
        Arc::new(Mutex::new(DockerState::new(run_id))),
        record_path.clone(),
        process,
    );
    let status = watchdog_main(record_path.clone(), 4242, deps, BTreeMap::new()).await;
    assert_eq!(status, 0);
    let cleaned = read_run_record(&record_path).unwrap();
    assert!(cleaned.cleanup_complete);
    assert_eq!(cleaned.cleanup_attempts, 1);
}

// Reports the parent as gone only after the parent has finished its own
// cleanup, which is the window where the parent exits right after cleaning.
struct ParentCleansThenExits {
    record_path: PathBuf,
}

impl ProcessControl for ParentCleansThenExits {
    fn alive(&self, _pid: u32) -> bool {
        let mut record = read_run_record(&self.record_path).unwrap();
        record.cleanup_complete = true;
        write_run_record(&self.record_path, &record).unwrap();
        false
    }

    fn command(&self, _pid: u32) -> String {
        String::new()
    }

    fn signal_group(&self, _pgid: u32, _signal: Signal) -> io::Result<()> {
        Ok(())
    }
}

// The parent can finish cleanup between the watchdog's record read and its
// liveness check, so cleanup must read the record again under its lock before
// cleaning a second time.
#[tokio::test]
async fn watchdog_skips_cleanup_the_parent_finished_just_before_exiting() {
    let directory = TestDir::new("watchdog-parent-cleaned");
    let record_path = directory.path().join("record.json");
    let run_id = "watchdog-parent-cleaned";
    let mut record = disposable_record(run_id);
    record.parent_pid = 4242;
    write_run_record(&record_path, &record).unwrap();
    let mut deps = watchdog_test_deps(
        Arc::new(Mutex::new(DockerState::new(run_id))),
        record_path.clone(),
        Arc::new(FakeProcess::new()),
    );
    deps.process = Arc::new(ParentCleansThenExits {
        record_path: record_path.clone(),
    });
    let status = watchdog_main(record_path.clone(), 4242, deps, BTreeMap::new()).await;
    assert_eq!(status, 0);
    assert_eq!(read_run_record(&record_path).unwrap().cleanup_attempts, 0);
}

#[tokio::test]
async fn watchdog_removes_a_run_directory_the_run_created() {
    let directory = TestDir::new("watchdog-owned-dir");
    let run_directory = directory.path().to_path_buf();
    let record_path = run_directory.join("record.json");
    let run_id = "watchdog-owned-dir";
    let mut record = disposable_record(run_id);
    record.parent_pid = 4242;
    record.record_directory_owned = true;
    record.run_directory = Some(run_directory.display().to_string());
    write_run_record(&record_path, &record).unwrap();
    let process = Arc::new(FakeProcess::new());
    let deps = watchdog_test_deps(
        Arc::new(Mutex::new(DockerState::new(run_id))),
        record_path,
        process,
    );
    let status = watchdog_main(
        run_directory.join("record.json"),
        4242,
        deps,
        BTreeMap::new(),
    )
    .await;
    assert_eq!(status, 0);
    assert!(!run_directory.exists());
}

#[tokio::test]
async fn watchdog_keeps_the_run_directory_when_cleanup_fails() {
    let directory = TestDir::new("watchdog-failed-dir");
    let run_directory = directory.path().to_path_buf();
    let record_path = run_directory.join("record.json");
    let run_id = "watchdog-failed-dir";
    let mut record = disposable_record(run_id);
    record.parent_pid = 4242;
    record.record_directory_owned = true;
    record.run_directory = Some(run_directory.display().to_string());
    write_run_record(&record_path, &record).unwrap();
    let docker = Arc::new(Mutex::new(DockerState::new(run_id)));
    docker.lock().unwrap().fail_remove = true;
    let process = Arc::new(FakeProcess::new());
    let deps = watchdog_test_deps(docker, record_path.clone(), process);
    let status = watchdog_main(record_path.clone(), 4242, deps, BTreeMap::new()).await;
    assert_eq!(status, 1);
    assert!(run_directory.exists());
    assert!(!read_run_record(&record_path).unwrap().cleanup_complete);
}

#[tokio::test]
async fn watchdog_cleanup_leaves_a_foreign_container() {
    let directory = TestDir::new("watchdog-foreign-container");
    let record_path = directory.path().join("record.json");
    let run_id = "watchdog-foreign";
    let mut record = disposable_record(run_id);
    record.parent_pid = 4242;
    write_run_record(&record_path, &record).unwrap();
    let docker = Arc::new(Mutex::new(DockerState::new(run_id)));
    docker.lock().unwrap().run_id = "someone-else".to_owned();
    let process = Arc::new(FakeProcess::new());
    let deps = watchdog_test_deps(docker.clone(), record_path.clone(), process);
    let status = watchdog_main(record_path.clone(), 4242, deps, BTreeMap::new()).await;
    assert_eq!(status, 0);
    assert!(!docker.lock().unwrap().removed);
}

#[tokio::test]
async fn watchdog_cleanup_leaves_a_foreign_engine_process() {
    let directory = TestDir::new("watchdog-foreign-process");
    let record_path = directory.path().join("record.json");
    let run_id = "watchdog-foreign-process";
    let mut record = disposable_record(run_id);
    record.parent_pid = 4242;
    record.engine_pid = Some(42);
    record.engine_pgid = Some(42);
    record.binary = "/bin/engine".to_owned();
    record.http_addr = Some("127.0.0.1:8080".to_owned());
    write_run_record(&record_path, &record).unwrap();
    let process = Arc::new(FakeProcess::new());
    process.set(42, true, "/bin/foreign --http-addr 127.0.0.1:8080");
    let deps = watchdog_test_deps(
        Arc::new(Mutex::new(DockerState::new(run_id))),
        record_path.clone(),
        process.clone(),
    );
    let status = watchdog_main(record_path.clone(), 4242, deps, BTreeMap::new()).await;
    assert_eq!(status, 0);
    assert!(process.signals().is_empty());
}

#[tokio::test]
async fn watchdog_existing_cleanup_detects_an_account_state_change() {
    let directory = TestDir::new("watchdog-existing-change");
    let record_path = directory.path().join("record.json");
    let before = snapshot_with(&[("FOREIGN", foreign_stream())]);
    let mut after = snapshot_with(&[
        ("FOREIGN", foreign_stream()),
        (
            ENGINE_STREAM,
            StreamSnapshot {
                config: json!({"name": ENGINE_STREAM}),
                ..StreamSnapshot::default()
            },
        ),
        (
            "INTRUDER",
            StreamSnapshot {
                config: json!({"name": "INTRUDER", "subjects": ["intruder.test"]}),
                ..StreamSnapshot::default()
            },
        ),
    ]);
    let state = FakeNatsState::new(after.clone());
    after.streams.clear();
    let mut record = existing_record(&before);
    record.parent_pid = 4242;
    write_run_record(&record_path, &record).unwrap();
    let deps = fake_deps(
        Arc::new(FakeCommands::new(|_| success(""))),
        Arc::new(FakeClock::new(0)),
        Arc::new(FakeProcess::new()),
        Arc::new(FakeConnector::new(ConnectBehavior::Broker(state.broker()))),
        Arc::new(FakeSpawner::default()),
    );
    let status = watchdog_main(
        record_path.clone(),
        4242,
        deps,
        env(&[(NATS_URL_ENV, "nats://127.0.0.1:4222")]),
    )
    .await;
    assert_eq!(status, 1);
    assert!(!read_run_record(&record_path).unwrap().cleanup_complete);
}

#[test]
fn a_zombie_parent_counts_as_gone() {
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("exit 0")
        .spawn()
        .unwrap();
    let pid = child.id();
    let process = support::live_harness::SystemProcess::new(Arc::new(
        support::live_harness::BoundedCommandRunner,
    ));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while process.alive(pid) {
        assert!(std::time::Instant::now() < deadline, "child did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.wait();
}

fn disposable_options_from_env() -> HarnessOptions {
    let mut options = HarnessOptions::from_env();
    options.env.remove(NATS_URL_ENV);
    options.env.remove(CREDS_ENV);
    options.env.remove(ANONYMOUS_ENV);
    options.env.remove(support::live_harness::RECORD_ENV);
    options
}

fn docker_container_exists(name: &str) -> bool {
    std::process::Command::new("docker")
        .args(["inspect", "--format", "{{.Id}}", name])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn process_is_gone(pid: u32) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat="])
        .output();
    match output {
        Ok(output) if output.status.success() => {
            let state = String::from_utf8_lossy(&output.stdout);
            let state = state.trim();
            state.is_empty() || state.starts_with('Z')
        }
        _ => true,
    }
}

async fn wait_for_file(path: &Path) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(contents) = fs::read_to_string(path) {
            return contents;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "child did not write {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_cleanup(record_path: &Path, container_name: &str, engine_pid: Option<u32>) {
    let directory = record_path.parent().unwrap().to_path_buf();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let container_gone = !docker_container_exists(container_name);
        let engine_gone = engine_pid.map(process_is_gone).unwrap_or(true);
        let directory_gone = !directory.exists();
        if container_gone && engine_gone && directory_gone {
            return;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "cleanup timed out: container_gone={container_gone} engine_gone={engine_gone} directory_gone={directory_gone} record={:?}",
                read_run_record(record_path)
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn live_child_command(mode: &str, ready: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .arg("--exact")
        .arg("live_harness_child_process")
        .arg("--ignored")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .env("DURABLE_RUST_LIVE_CHILD_MODE", mode)
        .env("DURABLE_RUST_LIVE_CHILD_READY", ready)
        .env(REQUIRED_ENV, "1")
        .env_remove(NATS_URL_ENV)
        .env_remove(CREDS_ENV)
        .env_remove(ANONYMOUS_ENV)
        .env_remove(support::live_harness::RECORD_ENV)
        .env_remove(support::live_harness::WATCHDOG_RECORD_ENV)
        .env_remove(support::live_harness::WATCHDOG_PARENT_ENV)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn disposable_run_cleans_its_own_resources() {
    let Some(live) = LiveHarness::start_or_skip(disposable_options_from_env()).await else {
        return;
    };
    let record = live.record().clone();
    let record_path = live.record_path.clone();
    let container_name = record.container_name.clone().unwrap();
    let engine_pid = record.engine_pid;
    assert!(record.container_id.is_some());
    assert!(engine_pid.is_some());
    assert!(record
        .broker_resources
        .iter()
        .any(|resource| resource == "stream WORKFLOW"));
    live.close().await.unwrap();
    assert!(!record_path.parent().unwrap().exists());
    assert!(!docker_container_exists(&container_name));
    assert!(engine_pid.map(process_is_gone).unwrap_or(true));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn two_disposable_runs_are_isolated_in_parallel() {
    let (first, second) = tokio::join!(
        LiveHarness::start_or_skip(disposable_options_from_env()),
        LiveHarness::start_or_skip(disposable_options_from_env())
    );
    let first = first.unwrap();
    let second = second.unwrap();
    assert_ne!(first.run_id, second.run_id);
    assert_ne!(
        first.record().container_name,
        second.record().container_name
    );
    assert_ne!(first.nats_url(), second.nats_url());

    let client_one = durable_nats_sdk::client::Client::connect(
        durable_nats_sdk::client::ClientConfig::new(first.nats_url(), first.http_url())
            .group("parallel-isolation")
            .pid("one"),
    )
    .await
    .unwrap();
    let client_two = durable_nats_sdk::client::Client::connect(
        durable_nats_sdk::client::ClientConfig::new(second.nats_url(), second.http_url())
            .group("parallel-isolation")
            .pid("two"),
    )
    .await
    .unwrap();
    let (_, handle_one) = client_one
        .promises()
        .create(durable_nats_sdk::promises::CreateOptions::new(
            "shared-parallel-promise",
            i64::MAX,
        ))
        .await
        .unwrap();
    let (_, handle_two) = client_two
        .promises()
        .create(durable_nats_sdk::promises::CreateOptions::new(
            "shared-parallel-promise",
            i64::MAX,
        ))
        .await
        .unwrap();
    client_one
        .promises()
        .resolve(
            "shared-parallel-promise",
            durable_nats_sdk::codec::encode(&"one").unwrap(),
        )
        .await
        .unwrap();
    client_two
        .promises()
        .resolve(
            "shared-parallel-promise",
            durable_nats_sdk::codec::encode(&"two").unwrap(),
        )
        .await
        .unwrap();
    let result_one: String = durable_nats_sdk::codec::decode(
        &tokio::time::timeout(Duration::from_secs(10), handle_one.await_result())
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap()
    .unwrap();
    let result_two: String = durable_nats_sdk::codec::decode(
        &tokio::time::timeout(Duration::from_secs(10), handle_two.await_result())
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(result_one, "one");
    assert_eq!(result_two, "two");
    first.close().await.unwrap();
    second.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn a_deliberately_failing_test_cleans_up() {
    let directory = TestDir::new("panic-child");
    let ready = directory.path().join("ready");
    let mut child = live_child_command("panic", &ready).spawn().unwrap();
    let record_path = PathBuf::from(wait_for_file(&ready).await);
    let record: LiveRunRecord =
        serde_json::from_slice(&fs::read(format!("{}.record", ready.display())).unwrap()).unwrap();
    let container_name = record.container_name.unwrap();
    let engine_pid = record.engine_pid;
    let status = child.wait().await.unwrap();
    assert!(!status.success());
    wait_for_cleanup(&record_path, &container_name, engine_pid).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn a_killed_test_process_is_cleaned_by_the_watchdog() {
    let directory = TestDir::new("killed-child");
    let ready = directory.path().join("ready");
    let mut child = live_child_command("sleep", &ready).spawn().unwrap();
    let record_path = PathBuf::from(wait_for_file(&ready).await);
    let record: LiveRunRecord =
        serde_json::from_slice(&fs::read(format!("{}.record", ready.display())).unwrap()).unwrap();
    let container_name = record.container_name.unwrap();
    let engine_pid = record.engine_pid;
    child.kill().await.unwrap();
    let _ = child.wait().await;
    wait_for_cleanup(&record_path, &container_name, engine_pid).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn engine_startup_failure_cleans_the_disposable_broker() {
    let directory = TestDir::new("engine-start-failure");
    let binary = directory.path().join("fake-engine");
    fs::write(&binary, "#!/bin/sh\nexit 7\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let run_id = format!("engine-start-failure-{}", std::process::id());
    let mut options = HarnessOptions::from_env();
    options.env.remove(NATS_URL_ENV);
    options.env.remove(CREDS_ENV);
    options.env.remove(ANONYMOUS_ENV);
    options.env.remove(support::live_harness::RECORD_ENV);
    options
        .env
        .insert(BINARY_ENV.to_owned(), binary.display().to_string());
    options.env.insert(REQUIRED_ENV.to_owned(), "1".to_owned());
    options.run_id = Some(run_id.clone());
    let error = LiveHarness::start(options).await.unwrap_err();
    assert!(error.reason().contains("engine failed to start"));
    let run_directory = std::env::temp_dir().join(format!("{CONTAINER_PREFIX}{run_id}"));
    assert!(!run_directory.exists());
    assert!(!docker_container_exists(&container_name(&run_id)));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn existing_broker_profile_preserves_a_foreign_stream() {
    let Some(broker) =
        LiveHarness::start_or_skip(disposable_options_from_env().broker_only()).await
    else {
        return;
    };
    let broker_url = broker.nats_url().to_owned();
    let nc = async_nats::connect(&broker_url).await.unwrap();
    let create = json!({
        "name": "FOREIGN",
        "subjects": ["foreign.test"],
        "storage": "file"
    });
    let response = nc
        .request(
            "$JS.API.STREAM.CREATE.FOREIGN",
            serde_json::to_vec(&create).unwrap().into(),
        )
        .await
        .unwrap();
    let response: Value = serde_json::from_slice(&response.payload).unwrap();
    assert!(response.get("error").is_none(), "{response}");
    nc.publish("foreign.test", "keep".into()).await.unwrap();
    nc.flush().await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let info = nc
            .request("$JS.API.STREAM.INFO.FOREIGN", Vec::new().into())
            .await
            .unwrap();
        let info: Value = serde_json::from_slice(&info.payload).unwrap();
        if info["state"]["messages"].as_u64() == Some(1) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "foreign message");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let mut options = HarnessOptions::from_env();
    options
        .env
        .insert(NATS_URL_ENV.to_owned(), broker_url.clone());
    options.env.insert(ANONYMOUS_ENV.to_owned(), "1".to_owned());
    options.env.remove(CREDS_ENV);
    options.env.remove(support::live_harness::RECORD_ENV);
    let Some(live) = LiveHarness::start_or_skip(options).await else {
        return;
    };
    assert!(!live.record().before_digest.is_empty());
    assert!(live
        .record()
        .before_streams
        .iter()
        .any(|stream| stream == "FOREIGN"));
    assert!(live
        .record()
        .broker_resources
        .iter()
        .any(|resource| resource == "stream WORKFLOW"));
    live.close().await.unwrap();

    let names = nc
        .request("$JS.API.STREAM.NAMES", Vec::new().into())
        .await
        .unwrap();
    let names: Value = serde_json::from_slice(&names.payload).unwrap();
    let streams = names["streams"].as_array().cloned().unwrap_or_default();
    assert!(streams.iter().any(|name| name == "FOREIGN"));
    assert!(!streams.iter().any(|name| name == ENGINE_STREAM));
    assert!(!streams.iter().any(|name| name == ENGINE_KV_STREAM));
    let message = nc
        .request(
            "$JS.API.STREAM.MSG.GET.FOREIGN",
            serde_json::to_vec(&json!({"seq": 1})).unwrap().into(),
        )
        .await
        .unwrap();
    let message: Value = serde_json::from_slice(&message.payload).unwrap();
    assert_eq!(message["message"]["data"], "a2VlcA==");
    broker.close().await.unwrap();
}
