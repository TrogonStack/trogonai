#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const REQUIRED_ENV: &str = "DURABLE_NATS_LIVE_REQUIRED";
pub const BINARY_ENV: &str = "DURABLE_NATS_E2E_BINARY";
pub const NATS_URL_ENV: &str = "DURABLE_NATS_LIVE_NATS_URL";
pub const CREDS_ENV: &str = "DURABLE_NATS_LIVE_NATS_CREDS";
pub const ANONYMOUS_ENV: &str = "DURABLE_NATS_LIVE_NATS_ANONYMOUS";
pub const DOCKER_ENV: &str = "DURABLE_NATS_LIVE_DOCKER";
pub const IMAGE_ENV: &str = "DURABLE_NATS_LIVE_BROKER_IMAGE";
pub const RECORD_ENV: &str = "DURABLE_NATS_LIVE_RECORD";

pub const DEFAULT_IMAGE: &str = "nats:2.14.6";
pub const CONTAINER_PREFIX: &str = "durable-rust-live-";
pub const CONTAINER_LABEL: &str = "durable-rust-live-run";
pub const ENGINE_STREAM: &str = "WORKFLOW";
pub const ENGINE_KV_STREAM: &str = "KV_WORKFLOW_STATE";
pub const ENGINE_STREAM_NAMES: [&str; 2] = [ENGINE_STREAM, ENGINE_KV_STREAM];
pub const ENGINE_CONSUMER_PREFIX: &str = "workflow-consumer-";
pub const ENGINE_SUBJECT_PREFIXES: [&str; 2] = ["workflow.requests.", "workflow.timeouts."];

pub const MAX_COMMAND_OUTPUT_BYTES: usize = 64 * 1024;
pub const MAX_BROKER_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_STREAMS: usize = 500;
pub const MAX_CONSUMERS_PER_STREAM: usize = 500;
pub const MAX_MESSAGES_PER_STREAM: usize = 10_000;
pub const MAX_TOTAL_MESSAGES: usize = 20_000;
pub const MAX_REPORTED_RESOURCES: usize = 50;
pub const WATCHDOG_POLL_MS: u64 = 200;
pub const WATCHDOG_EXIT_TIMEOUT_MS: u64 = 5_000;
pub const ENGINE_TERM_GRACE_MS: u64 = 2_000;
pub const ENGINE_KILL_GRACE_MS: u64 = 1_000;
pub const LOCK_TIMEOUT_MS: u64 = 30_000;
const CHILD_REAP_TIMEOUT: Duration = Duration::from_secs(10);
const ENGINE_START_ATTEMPTS: usize = 3;
const ENGINE_READY_BANNER: &str = "Server started.";
const MAX_ENGINE_LOG_SCAN_BYTES: u64 = 1 << 20;

pub const REASON_CONTAINER_RUNTIME: &str =
    "container runtime unavailable: set DURABLE_NATS_LIVE_DOCKER or start the docker daemon";
pub const REASON_ENGINE_BINARY: &str = "engine binary missing or not executable: set DURABLE_NATS_E2E_BINARY to a built durable-nats executable";
pub const REASON_BROKER_UNREACHABLE: &str = "broker unreachable: check DURABLE_NATS_LIVE_NATS_URL";
pub const REASON_ISOLATION_CONFIG: &str = "isolation not satisfiable: set DURABLE_NATS_LIVE_NATS_CREDS or DURABLE_NATS_LIVE_NATS_ANONYMOUS=1 for a dedicated broker account";
pub const REASON_ENGINE_START: &str =
    "engine failed to start: check DURABLE_NATS_E2E_BINARY and the engine log";

const STATE_FIELDS: [&str; 7] = [
    "messages",
    "bytes",
    "first_seq",
    "last_seq",
    "consumer_count",
    "num_subjects",
    "num_deleted",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveError {
    Prerequisite(String),
    Isolation(String),
    Cleanup(String),
    Internal(String),
}

impl LiveError {
    pub fn reason(&self) -> &str {
        match self {
            Self::Prerequisite(reason)
            | Self::Isolation(reason)
            | Self::Cleanup(reason)
            | Self::Internal(reason) => reason,
        }
    }

    pub fn is_prerequisite(&self) -> bool {
        matches!(self, Self::Prerequisite(_) | Self::Isolation(_))
    }
}

impl std::fmt::Display for LiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

impl std::error::Error for LiveError {}

impl From<io::Error> for LiveError {
    fn from(value: io::Error) -> Self {
        Self::Internal(value.to_string())
    }
}

pub type LiveResult<T> = Result<T, LiveError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    #[default]
    Disposable,
    Existing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveRunRecord {
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub profile: Profile,
    #[serde(default)]
    pub parent_pid: u32,
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default)]
    pub container_name: Option<String>,
    #[serde(default)]
    pub container_id: Option<String>,
    #[serde(default)]
    pub engine_pid: Option<u32>,
    #[serde(default)]
    pub engine_pgid: Option<u32>,
    #[serde(default)]
    pub http_addr: Option<String>,
    #[serde(default)]
    pub binary: String,
    #[serde(default)]
    pub nats_url: Option<String>,
    #[serde(default)]
    pub broker_port: Option<u16>,
    #[serde(default)]
    pub probe_stream: Option<String>,
    #[serde(default)]
    pub before_streams: Vec<String>,
    #[serde(default)]
    pub before_consumers: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub before_digest: String,
    #[serde(default)]
    pub broker_resources: Vec<String>,
    #[serde(default)]
    pub broker_resources_removed: Vec<String>,
    #[serde(default)]
    pub credentials_source: Option<String>,
    #[serde(default)]
    pub engine_enabled: bool,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub cleanup_complete: bool,
    #[serde(default)]
    pub cleanup_attempts: u64,
    #[serde(default)]
    pub record_directory_owned: bool,
    #[serde(default)]
    pub run_directory: Option<String>,
    #[serde(default)]
    pub watchdog_pid: Option<u32>,
}

impl Default for LiveRunRecord {
    fn default() -> Self {
        Self {
            run_id: String::new(),
            profile: Profile::Disposable,
            parent_pid: 0,
            created_at_ms: 0,
            container_name: None,
            container_id: None,
            engine_pid: None,
            engine_pgid: None,
            http_addr: None,
            binary: String::new(),
            nats_url: None,
            broker_port: None,
            probe_stream: None,
            before_streams: Vec::new(),
            before_consumers: BTreeMap::new(),
            before_digest: String::new(),
            broker_resources: Vec::new(),
            broker_resources_removed: Vec::new(),
            credentials_source: None,
            engine_enabled: true,
            phase: "new".to_owned(),
            cleanup_complete: false,
            cleanup_attempts: 0,
            record_directory_owned: false,
            run_directory: None,
            watchdog_pid: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub timeout: Duration,
}

impl CommandSpec {
    pub fn new(
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
        timeout: Duration,
    ) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            timeout,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub truncated: bool,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.status == Some(0) && !self.timed_out
    }
}

pub trait CommandRunner: Send + Sync {
    fn run(&self, spec: &CommandSpec) -> io::Result<CommandOutput>;
}

#[derive(Debug, Default)]
pub struct BoundedCommandRunner;

pub fn drain_capped(mut reader: impl Read, cap: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                if kept.len() < cap {
                    let take = count.min(cap - kept.len());
                    kept.extend_from_slice(&buffer[..take]);
                    if take < count {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    (kept, truncated)
}

impl CommandRunner for BoundedCommandRunner {
    fn run(&self, spec: &CommandSpec) -> io::Result<CommandOutput> {
        let mut child = Command::new(&spec.program)
            .args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdout_reader = std::thread::spawn(move || {
            stdout
                .map(|reader| drain_capped(reader, MAX_COMMAND_OUTPUT_BYTES))
                .unwrap_or_default()
        });
        let stderr_reader = std::thread::spawn(move || {
            stderr
                .map(|reader| drain_capped(reader, MAX_COMMAND_OUTPUT_BYTES))
                .unwrap_or_default()
        });

        let deadline = Instant::now() + spec.timeout;
        let mut timed_out = false;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                let _ = child.kill();
                break child.wait()?;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let (stdout, stdout_truncated) = stdout_reader.join().unwrap_or_default();
        let (stderr, stderr_truncated) = stderr_reader.join().unwrap_or_default();
        Ok(CommandOutput {
            status: status.code(),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            timed_out,
            truncated: stdout_truncated || stderr_truncated,
        })
    }
}

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
    fn monotonic_ms(&self) -> u64;
    fn sleep_ms(&self, milliseconds: u64);
}

#[derive(Debug)]
pub struct SystemClock {
    start: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }

    fn monotonic_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn sleep_ms(&self, milliseconds: u64) {
        std::thread::sleep(Duration::from_millis(milliseconds));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Terminate,
    Kill,
}

impl Signal {
    fn number(self) -> i32 {
        match self {
            Self::Terminate => 15,
            Self::Kill => 9,
        }
    }
}

pub trait ProcessControl: Send + Sync {
    fn alive(&self, pid: u32) -> bool;
    fn command(&self, pid: u32) -> String;
    fn signal_group(&self, pgid: u32, signal: Signal) -> io::Result<()>;
}

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
}

#[derive(Clone)]
pub struct SystemProcess {
    commands: Arc<dyn CommandRunner>,
}

impl SystemProcess {
    pub fn new(commands: Arc<dyn CommandRunner>) -> Self {
        Self { commands }
    }

    fn state(&self, pid: u32) -> String {
        let output = self.commands.run(&CommandSpec::new(
            "ps",
            ["-p", &pid.to_string(), "-o", "stat="],
            Duration::from_secs(5),
        ));
        output
            .ok()
            .filter(CommandOutput::success)
            .map(|output| output.stdout.trim().to_owned())
            .unwrap_or_default()
    }
}

impl ProcessControl for SystemProcess {
    fn alive(&self, pid: u32) -> bool {
        if pid == 0 || pid > i32::MAX as u32 {
            return false;
        }
        #[cfg(unix)]
        {
            let result = unsafe { kill(pid as i32, 0) };
            if result != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(1) {
                    return false;
                }
            }
            !self.state(pid).starts_with('Z')
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    fn command(&self, pid: u32) -> String {
        self.commands
            .run(&CommandSpec::new(
                "ps",
                ["-p", &pid.to_string(), "-o", "command="],
                Duration::from_secs(5),
            ))
            .ok()
            .filter(CommandOutput::success)
            .map(|output| output.stdout.trim().to_owned())
            .unwrap_or_default()
    }

    fn signal_group(&self, pgid: u32, signal: Signal) -> io::Result<()> {
        if pgid == 0 || pgid > i32::MAX as u32 {
            return Ok(());
        }
        #[cfg(unix)]
        {
            let result = unsafe { kill(-(pgid as i32), signal.number()) };
            if result == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(3) {
                return Ok(());
            }
            Err(error)
        }
        #[cfg(not(unix))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "process groups are unsupported on this platform",
            ))
        }
    }
}

pub struct SpawnedProcess {
    pub pid: u32,
    pub pgid: u32,
    pub child: Option<tokio::process::Child>,
}

pub trait ProcessSpawner: Send + Sync {
    fn spawn_engine(
        &self,
        binary: &Path,
        args: &[String],
        cwd: &Path,
        log_path: &Path,
    ) -> io::Result<SpawnedProcess>;

    fn spawn_watchdog(
        &self,
        record_path: &Path,
        parent_pid: u32,
        log_path: &Path,
        env: &BTreeMap<String, String>,
    ) -> io::Result<SpawnedProcess>;
}

pub struct SystemSpawner;

fn open_log(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn spawn_detached(
    program: &Path,
    args: &[String],
    cwd: &Path,
    log_path: &Path,
) -> io::Result<SpawnedProcess> {
    let log = open_log(log_path)?;
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .kill_on_drop(false);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.as_std_mut().process_group(0);
    }
    let child = command.spawn()?;
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("spawned process has no pid"))?;
    Ok(SpawnedProcess {
        pid,
        pgid: pid,
        child: Some(child),
    })
}

impl ProcessSpawner for SystemSpawner {
    fn spawn_engine(
        &self,
        binary: &Path,
        args: &[String],
        cwd: &Path,
        log_path: &Path,
    ) -> io::Result<SpawnedProcess> {
        spawn_detached(binary, args, cwd, log_path)
    }

    fn spawn_watchdog(
        &self,
        record_path: &Path,
        parent_pid: u32,
        log_path: &Path,
        env: &BTreeMap<String, String>,
    ) -> io::Result<SpawnedProcess> {
        let executable = std::env::current_exe()?;
        let cwd = std::env::current_dir()?;
        let mut command = tokio::process::Command::new(executable);
        command
            .arg("--exact")
            .arg("support::live_watchdog_entry")
            .arg("--ignored")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .current_dir(cwd)
            .env(WATCHDOG_RECORD_ENV, record_path)
            .env(WATCHDOG_PARENT_ENV, parent_pid.to_string())
            .stdin(Stdio::null())
            .kill_on_drop(false);
        for (key, value) in env {
            if key != RECORD_ENV && key != WATCHDOG_RECORD_ENV && key != WATCHDOG_PARENT_ENV {
                command.env(key, value);
            }
        }
        let log = open_log(log_path)?;
        command
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.as_std_mut().process_group(0);
        }
        let child = command.spawn()?;
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("watchdog has no pid"))?;
        Ok(SpawnedProcess {
            pid,
            pgid: pid,
            child: Some(child),
        })
    }
}

pub const WATCHDOG_RECORD_ENV: &str = "DURABLE_NATS_LIVE_WATCHDOG_RECORD";
pub const WATCHDOG_PARENT_ENV: &str = "DURABLE_NATS_LIVE_WATCHDOG_PARENT";

#[async_trait]
pub trait BrokerApi: Send + Sync {
    async fn request(&self, subject: &str, payload: Value) -> Result<Value, String>;
}

#[async_trait]
pub trait BrokerConnector: Send + Sync {
    async fn connect(
        &self,
        url: &str,
        credentials: Option<&Credentials>,
    ) -> Result<Box<dyn BrokerApi>, String>;
}

#[derive(Clone)]
pub struct NatsConnector;

pub struct NatsBroker {
    client: async_nats::Client,
}

pub fn decode_broker_payload(payload: &[u8]) -> Result<Value, String> {
    if payload.len() > MAX_BROKER_RESPONSE_BYTES {
        return Err("broker response exceeded the snapshot bound".to_owned());
    }
    serde_json::from_slice(payload).map_err(|error| error.to_string())
}

#[async_trait]
impl BrokerApi for NatsBroker {
    async fn request(&self, subject: &str, payload: Value) -> Result<Value, String> {
        let bytes = serde_json::to_vec(&payload).map_err(|error| error.to_string())?;
        let message = tokio::time::timeout(
            Duration::from_secs(5),
            self.client.request(subject.to_owned(), bytes.into()),
        )
        .await
        .map_err(|_| "broker request timed out".to_owned())?
        .map_err(|error| error.to_string())?;
        decode_broker_payload(&message.payload)
    }
}

#[async_trait]
impl BrokerConnector for NatsConnector {
    async fn connect(
        &self,
        url: &str,
        credentials: Option<&Credentials>,
    ) -> Result<Box<dyn BrokerApi>, String> {
        let mut options = async_nats::ConnectOptions::new()
            .connection_timeout(Duration::from_secs(3))
            .max_reconnects(Some(0));
        if let Some(credentials) = credentials {
            if let Some(token) = &credentials.token {
                options = options.token(token.clone());
            } else if let Some(user) = &credentials.user {
                options = options.user_and_password(
                    user.clone(),
                    credentials.password.clone().unwrap_or_default(),
                );
            }
        }
        let client = tokio::time::timeout(Duration::from_secs(10), options.connect(url))
            .await
            .map_err(|_| "broker connect timed out".to_owned())?
            .map_err(|error| error.to_string())?;
        Ok(Box::new(NatsBroker { client }))
    }
}

#[derive(Clone)]
pub struct HarnessDeps {
    pub commands: Arc<dyn CommandRunner>,
    pub clock: Arc<dyn Clock>,
    pub process: Arc<dyn ProcessControl>,
    pub broker: Arc<dyn BrokerConnector>,
    pub spawner: Arc<dyn ProcessSpawner>,
}

impl Default for HarnessDeps {
    fn default() -> Self {
        let commands: Arc<dyn CommandRunner> = Arc::new(BoundedCommandRunner);
        Self {
            commands: commands.clone(),
            clock: Arc::new(SystemClock::default()),
            process: Arc::new(SystemProcess::new(commands)),
            broker: Arc::new(NatsConnector),
            spawner: Arc::new(SystemSpawner),
        }
    }
}

#[derive(Clone)]
pub struct HarnessOptions {
    pub env: BTreeMap<String, String>,
    pub run_id: Option<String>,
    pub record_path: Option<PathBuf>,
    pub extra_args: Vec<String>,
    pub engine: bool,
    pub deps: HarnessDeps,
}

impl Default for HarnessOptions {
    fn default() -> Self {
        Self {
            env: BTreeMap::new(),
            run_id: None,
            record_path: None,
            extra_args: Vec::new(),
            engine: true,
            deps: HarnessDeps::default(),
        }
    }
}

impl HarnessOptions {
    pub fn from_env() -> Self {
        Self {
            env: std::env::vars().collect(),
            ..Self::default()
        }
    }

    pub fn with_env(env: BTreeMap<String, String>) -> Self {
        Self {
            env,
            ..Self::default()
        }
    }

    pub fn broker_only(mut self) -> Self {
        self.engine = false;
        self
    }
}

#[derive(Clone)]
pub struct Credentials {
    pub user: Option<String>,
    pub password: Option<String>,
    pub token: Option<String>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

pub fn new_run_id(now_ms: u64, pid: u32, random: u64) -> String {
    format!("{now_ms:x}-{pid:x}-{random:016x}")
}

pub fn container_name(run_id: &str) -> String {
    format!("{CONTAINER_PREFIX}{run_id}")
}

pub fn container_label(run_id: &str) -> String {
    format!("{CONTAINER_LABEL}={run_id}")
}

pub fn default_binary() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/debug/durable-nats")
}

pub fn resolve_engine_binary(env: &BTreeMap<String, String>) -> LiveResult<PathBuf> {
    let path = env
        .get(BINARY_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_binary);
    let metadata = fs::metadata(&path)
        .map_err(|_| LiveError::Prerequisite(REASON_ENGINE_BINARY.to_owned()))?;
    if !metadata.is_file() || !is_executable(&metadata) {
        return Err(LiveError::Prerequisite(REASON_ENGINE_BINARY.to_owned()));
    }
    fs::canonicalize(&path).map_err(|_| LiveError::Prerequisite(REASON_ENGINE_BINARY.to_owned()))
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(metadata: &fs::Metadata) -> bool {
    !metadata.permissions().readonly()
}

pub fn write_run_record(path: &Path, record: &LiveRunRecord) -> LiveResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("record");
    let temporary = path.with_file_name(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        record.cleanup_attempts
    ));
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|error| LiveError::Internal(error.to_string()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    Ok(())
}

pub fn read_run_record(path: &Path) -> Option<LiveRunRecord> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn redact_url(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_owned();
    };
    let authority_start = scheme_end + 3;
    let authority_end = url[authority_start..]
        .find('/')
        .map(|offset| authority_start + offset)
        .unwrap_or(url.len());
    let authority = &url[authority_start..authority_end];
    let Some(at) = authority.rfind('@') else {
        return url.to_owned();
    };
    format!(
        "{}://{}{}",
        &url[..scheme_end],
        &authority[at + 1..],
        &url[authority_end..]
    )
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[index + 1..index + 3]) {
                if let Ok(value) = u8::from_str_radix(hex, 16) {
                    output.push(value);
                    index += 3;
                    continue;
                }
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

pub fn credentials_from_url(url: &str) -> Option<Credentials> {
    let scheme_end = url.find("://")?;
    let authority_start = scheme_end + 3;
    let authority_end = url[authority_start..]
        .find('/')
        .map(|offset| authority_start + offset)
        .unwrap_or(url.len());
    let authority = &url[authority_start..authority_end];
    let at = authority.rfind('@')?;
    let userinfo = &authority[..at];
    let (user, password) = userinfo
        .split_once(':')
        .map(|(user, password)| (user, Some(password)))
        .unwrap_or((userinfo, None));
    Some(Credentials {
        user: Some(percent_decode(user)),
        password: password.map(percent_decode),
        token: None,
    })
}

pub fn load_credentials(
    url: &str,
    credentials_path: Option<&str>,
) -> LiveResult<Option<Credentials>> {
    let Some(path) = credentials_path.filter(|value| !value.is_empty()) else {
        return Ok(credentials_from_url(url));
    };
    let raw = fs::read_to_string(path).map_err(|_| {
        LiveError::Prerequisite(
            "credentials file unreadable: set DURABLE_NATS_LIVE_NATS_CREDS to a readable JSON file"
                .to_owned(),
        )
    })?;
    let value: Value = serde_json::from_str(&raw).map_err(|_| {
        LiveError::Prerequisite(
            "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS must contain JSON".to_owned(),
        )
    })?;
    let object = value.as_object().ok_or_else(|| {
        LiveError::Prerequisite(
            "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS must contain an object"
                .to_owned(),
        )
    })?;
    let token = match object.get("token") {
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(LiveError::Prerequisite(
                "credentials file invalid: token must be a string".to_owned(),
            ))
        }
        None => None,
    };
    let user = match object.get("user") {
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(LiveError::Prerequisite(
                "credentials file invalid: user must be a string".to_owned(),
            ))
        }
        None => None,
    };
    let password = match object.get("password") {
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(LiveError::Prerequisite(
                "credentials file invalid: password must be a string".to_owned(),
            ))
        }
        None => None,
    };
    if token.is_none() && user.is_none() {
        return Err(LiveError::Prerequisite(
            "credentials file invalid: supply token or user in DURABLE_NATS_LIVE_NATS_CREDS"
                .to_owned(),
        ));
    }
    Ok(Some(Credentials {
        user,
        password,
        token,
    }))
}

pub fn env_flag(env: &BTreeMap<String, String>, name: &str) -> bool {
    env.get(name).is_some_and(|value| value == "1")
}

pub fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_owned();
    value.push(suffix);
    PathBuf::from(value)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AccountSnapshot {
    pub streams: BTreeMap<String, StreamSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StreamSnapshot {
    pub config: Value,
    pub state: BTreeMap<String, Value>,
    pub consumers: BTreeMap<String, Value>,
    pub messages: Vec<Value>,
}

fn api_failed(response: &Value) -> bool {
    match response.get("error") {
        None | Some(Value::Null) => false,
        Some(Value::Object(error)) => !error.is_empty(),
        Some(_) => true,
    }
}

fn response_error(response: &Value, context: &str) -> LiveError {
    let code = response
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_i64);
    match code {
        Some(code) => LiveError::Isolation(format!("{context} failed with broker code {code}")),
        None => LiveError::Isolation(format!("{context} failed")),
    }
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub async fn list_streams(nc: &dyn BrokerApi) -> LiveResult<Vec<String>> {
    let mut names = BTreeSet::new();
    let mut offset = 0_usize;
    let mut pages = 0_usize;
    loop {
        pages += 1;
        if pages > MAX_STREAMS + 1 {
            return Err(LiveError::Isolation(
                "broker stream inventory did not terminate within its bound".to_owned(),
            ));
        }
        let payload = if offset == 0 {
            json!({})
        } else {
            json!({ "offset": offset })
        };
        let response = nc
            .request("$JS.API.STREAM.NAMES", payload)
            .await
            .map_err(LiveError::Isolation)?;
        if api_failed(&response) {
            return Err(response_error(&response, "broker stream inventory"));
        }
        let total = response.get("total").and_then(Value::as_u64).unwrap_or(0);
        if total > MAX_STREAMS as u64 {
            return Err(LiveError::Isolation(format!(
                "broker state too large to snapshot: {total} streams exceeds {MAX_STREAMS}"
            )));
        }
        let batch = string_array(response.get("streams"));
        let before = names.len();
        names.extend(batch.iter().cloned());
        if names.len() > MAX_STREAMS {
            return Err(LiveError::Isolation(format!(
                "broker state too large to snapshot: more than {MAX_STREAMS} streams"
            )));
        }
        if batch.is_empty() {
            break;
        }
        if names.len() == before {
            if (names.len() as u64) < total {
                return Err(LiveError::Isolation(
                    "broker stream inventory did not advance".to_owned(),
                ));
            }
            break;
        }
        offset = names.len();
    }
    Ok(names.into_iter().collect())
}

pub async fn list_consumers(nc: &dyn BrokerApi, stream: &str) -> LiveResult<Vec<String>> {
    let mut names = BTreeSet::new();
    let mut offset = 0_usize;
    let mut pages = 0_usize;
    loop {
        pages += 1;
        if pages > MAX_CONSUMERS_PER_STREAM + 1 {
            return Err(LiveError::Isolation(
                "broker consumer inventory did not terminate within its bound".to_owned(),
            ));
        }
        let payload = if offset == 0 {
            json!({})
        } else {
            json!({ "offset": offset })
        };
        let response = nc
            .request(&format!("$JS.API.CONSUMER.NAMES.{stream}"), payload)
            .await
            .map_err(LiveError::Isolation)?;
        if api_failed(&response) {
            return Err(response_error(&response, "broker consumer inventory"));
        }
        let total = response.get("total").and_then(Value::as_u64).unwrap_or(0);
        if total > MAX_CONSUMERS_PER_STREAM as u64 {
            return Err(LiveError::Isolation(format!(
                "broker state too large to snapshot: {total} consumers on {stream} exceeds {MAX_CONSUMERS_PER_STREAM}"
            )));
        }
        let batch = string_array(response.get("consumers"));
        let before = names.len();
        names.extend(batch.iter().cloned());
        if names.len() > MAX_CONSUMERS_PER_STREAM {
            return Err(LiveError::Isolation(format!(
                "broker state too large to snapshot: more than {MAX_CONSUMERS_PER_STREAM} consumers on {stream}"
            )));
        }
        if batch.is_empty() {
            break;
        }
        if names.len() == before {
            if (names.len() as u64) < total {
                return Err(LiveError::Isolation(
                    "broker consumer inventory did not advance".to_owned(),
                ));
            }
            break;
        }
        offset = names.len();
    }
    Ok(names.into_iter().collect())
}

fn number_field(record: &BTreeMap<String, Value>, key: &str) -> u64 {
    record.get(key).and_then(Value::as_u64).unwrap_or(0)
}

async fn read_messages(
    nc: &dyn BrokerApi,
    stream: &str,
    state: &BTreeMap<String, Value>,
    budget: usize,
) -> LiveResult<Vec<Value>> {
    let first = number_field(state, "first_seq");
    let last = number_field(state, "last_seq");
    let count = number_field(state, "messages");
    if count == 0 && (first == 0 || last < first) {
        return Ok(Vec::new());
    }
    if last < first {
        return Err(LiveError::Isolation(format!(
            "broker state too large to snapshot: inverted message range on {stream}"
        )));
    }
    let range = last - first + 1;
    if count > range {
        return Err(LiveError::Isolation(format!(
            "broker state too large to snapshot: message count exceeds sequence range on {stream}"
        )));
    }
    if range > MAX_MESSAGES_PER_STREAM as u64 || range > budget as u64 {
        return Err(LiveError::Isolation(format!(
            "broker state too large to snapshot: {range} messages on {stream} exceeds the snapshot bound"
        )));
    }
    let mut messages = Vec::new();
    for sequence in first..=last {
        let response = nc
            .request(
                &format!("$JS.API.STREAM.MSG.GET.{stream}"),
                json!({ "seq": sequence }),
            )
            .await
            .map_err(LiveError::Isolation)?;
        if api_failed(&response) {
            continue;
        }
        if let Some(message) = response.get("message") {
            messages.push(message.clone());
        }
    }
    Ok(messages)
}

pub async fn snapshot_account(nc: &dyn BrokerApi) -> LiveResult<AccountSnapshot> {
    let mut streams = BTreeMap::new();
    let mut message_budget = MAX_TOTAL_MESSAGES;
    for name in list_streams(nc).await? {
        let info = nc
            .request(&format!("$JS.API.STREAM.INFO.{name}"), json!({}))
            .await
            .map_err(LiveError::Isolation)?;
        if api_failed(&info) {
            return Err(response_error(&info, "broker stream inspection"));
        }
        let config = info.get("config").cloned().unwrap_or(Value::Null);
        let state_value = info.get("state").cloned().unwrap_or(Value::Null);
        let state_object = state_value.as_object().cloned().unwrap_or_default();
        let state: BTreeMap<String, Value> = STATE_FIELDS
            .iter()
            .map(|field| {
                (
                    (*field).to_owned(),
                    state_object.get(*field).cloned().unwrap_or(Value::Null),
                )
            })
            .collect();
        let mut consumers = BTreeMap::new();
        for consumer in list_consumers(nc, &name).await? {
            let consumer_info = nc
                .request(
                    &format!("$JS.API.CONSUMER.INFO.{name}.{consumer}"),
                    json!({}),
                )
                .await
                .map_err(LiveError::Isolation)?;
            if api_failed(&consumer_info) {
                return Err(response_error(&consumer_info, "broker consumer inspection"));
            }
            consumers.insert(
                consumer,
                consumer_info.get("config").cloned().unwrap_or(Value::Null),
            );
        }
        let messages = read_messages(nc, &name, &state, message_budget).await?;
        message_budget = message_budget.saturating_sub(messages.len());
        streams.insert(
            name,
            StreamSnapshot {
                config,
                state,
                consumers,
                messages,
            },
        );
    }
    Ok(AccountSnapshot { streams })
}

fn subjects_of(stream: &StreamSnapshot) -> Vec<String> {
    stream
        .config
        .get("subjects")
        .and_then(Value::as_array)
        .map(|subjects| {
            subjects
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub fn engine_resources(snapshot: &AccountSnapshot) -> Vec<String> {
    let mut found = Vec::new();
    let mut omitted = 0_usize;
    let mut add = |entry: String| {
        if found.len() < MAX_REPORTED_RESOURCES {
            found.push(entry);
        } else {
            omitted += 1;
        }
    };
    for (name, stream) in &snapshot.streams {
        if ENGINE_STREAM_NAMES.contains(&name.as_str()) {
            add(format!("stream {name}"));
        }
        if subjects_of(stream).iter().any(|subject| {
            ENGINE_SUBJECT_PREFIXES
                .iter()
                .any(|prefix| subject.starts_with(prefix))
        }) {
            add(format!("subjects on stream {name}"));
        }
        for consumer in stream.consumers.keys() {
            if consumer.starts_with(ENGINE_CONSUMER_PREFIX) {
                add(format!("consumer {consumer} on stream {name}"));
            }
        }
    }
    if omitted > 0 {
        found.push(format!("and {omitted} more engine resources"));
    }
    found
}

pub fn snapshot_diff(before: &AccountSnapshot, after: &AccountSnapshot) -> String {
    let before_names: BTreeSet<&String> = before.streams.keys().collect();
    let after_names: BTreeSet<&String> = after.streams.keys().collect();
    let added: Vec<&str> = after_names
        .difference(&before_names)
        .map(|name| name.as_str())
        .collect();
    let removed: Vec<&str> = before_names
        .difference(&after_names)
        .map(|name| name.as_str())
        .collect();
    let mut parts = Vec::new();
    if !added.is_empty() || !removed.is_empty() {
        parts.push(format!(
            "streams added={} removed={}",
            added.join(","),
            removed.join(",")
        ));
    }
    for name in before_names.intersection(&after_names) {
        let name = (*name).clone();
        if before.streams.get(&name) != after.streams.get(&name) {
            parts.push(format!("stream {name} changed"));
        }
    }
    if parts.is_empty() {
        "unknown change".to_owned()
    } else {
        parts.join("; ")
    }
}

pub fn snapshot_digest(snapshot: &AccountSnapshot) -> String {
    let bytes = serde_json::to_vec(snapshot).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub async fn delete_stream(nc: &dyn BrokerApi, name: &str) -> LiveResult<()> {
    let response = nc
        .request(&format!("$JS.API.STREAM.DELETE.{name}"), json!({}))
        .await
        .map_err(LiveError::Cleanup)?;
    let missing = response
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_i64)
        == Some(404);
    if api_failed(&response) && !missing && response.get("success") != Some(&Value::Bool(true)) {
        return Err(LiveError::Cleanup(format!(
            "failed to remove run-created stream {name}"
        )));
    }
    Ok(())
}

#[derive(Clone)]
pub struct Docker {
    pub cli: String,
    pub commands: Arc<dyn CommandRunner>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedContainer {
    pub id: String,
    pub name: String,
    pub run_id: String,
}

impl Docker {
    fn run(&self, args: &[&str], timeout: Duration) -> LiveResult<CommandOutput> {
        self.commands
            .run(&CommandSpec::new(
                self.cli.clone(),
                args.iter().copied(),
                timeout,
            ))
            .map_err(|error| LiveError::Cleanup(format!("container CLI failed: {error}")))
    }

    pub fn require_available(&self) -> LiveResult<()> {
        let output = self
            .commands
            .run(&CommandSpec::new(
                self.cli.clone(),
                ["info", "--format", "{{.ServerVersion}}"],
                Duration::from_secs(15),
            ))
            .map_err(|_| LiveError::Prerequisite(REASON_CONTAINER_RUNTIME.to_owned()))?;
        if !output.success() || output.stdout.trim().is_empty() || output.truncated {
            return Err(LiveError::Prerequisite(REASON_CONTAINER_RUNTIME.to_owned()));
        }
        Ok(())
    }

    pub fn create_broker(&self, name: &str, run_id: &str, image: &str) -> LiveResult<String> {
        let label = container_label(run_id);
        let output = self.run(
            &[
                "run",
                "--detach",
                "--name",
                name,
                "--label",
                &label,
                "--publish",
                "127.0.0.1::4222",
                image,
                "--jetstream",
            ],
            Duration::from_secs(60),
        )?;
        if !output.success() || output.truncated {
            return Err(LiveError::Prerequisite(
                "broker container failed to start: check DURABLE_NATS_LIVE_BROKER_IMAGE".to_owned(),
            ));
        }
        let id = output.stdout.trim().to_owned();
        if id.is_empty() {
            return Err(LiveError::Prerequisite(
                "broker container failed to start: container id was empty".to_owned(),
            ));
        }
        Ok(id)
    }

    pub fn broker_port(&self, container_id: &str) -> LiveResult<u16> {
        let output = self.run(&["port", container_id, "4222/tcp"], Duration::from_secs(15))?;
        if !output.success() || output.truncated {
            return Err(LiveError::Cleanup(
                "broker container port inspection failed".to_owned(),
            ));
        }
        parse_published_port(&output.stdout).ok_or_else(|| {
            LiveError::Cleanup("broker container port inspection returned no port".to_owned())
        })
    }

    pub fn inspect_named(
        &self,
        name: &str,
        run_id: &str,
        expected_id: Option<&str>,
    ) -> LiveResult<Option<OwnedContainer>> {
        let format = format!(
            "{{{{.Id}}}}\t{{{{.Name}}}}\t{{{{index .Config.Labels \"{CONTAINER_LABEL}\"}}}}"
        );
        let output = self.run(
            &["inspect", "--format", &format, name],
            Duration::from_secs(20),
        )?;
        if !output.success() {
            let stderr = output.stderr.to_ascii_lowercase();
            if stderr.contains("no such object") || stderr.contains("no such container") {
                return Ok(None);
            }
            return Err(LiveError::Cleanup(
                "broker container inspection failed".to_owned(),
            ));
        }
        if output.truncated {
            return Err(LiveError::Cleanup(
                "broker container inspection output exceeded its bound".to_owned(),
            ));
        }
        let mut parts = output.stdout.trim_end().split('\t');
        let id = parts.next().unwrap_or_default();
        let actual_name = parts.next().unwrap_or_default().trim_start_matches('/');
        let label = parts.next().unwrap_or_default();
        if parts.next().is_some() || id.is_empty() || actual_name != name || label != run_id {
            return Ok(None);
        }
        if expected_id.is_some_and(|expected| expected != id) {
            return Ok(None);
        }
        Ok(Some(OwnedContainer {
            id: id.to_owned(),
            name: actual_name.to_owned(),
            run_id: label.to_owned(),
        }))
    }

    fn inspect_id_exists(&self, id: &str) -> LiveResult<bool> {
        let output = self.run(
            &["inspect", "--format", "{{.Id}}", id],
            Duration::from_secs(5),
        )?;
        if output.success() {
            return Ok(true);
        }
        let stderr = output.stderr.to_ascii_lowercase();
        if stderr.contains("no such object") || stderr.contains("no such container") {
            return Ok(false);
        }
        Err(LiveError::Cleanup(
            "broker container absence inspection failed".to_owned(),
        ))
    }

    pub fn remove_owned(
        &self,
        name: &str,
        run_id: &str,
        expected_id: Option<&str>,
        clock: &dyn Clock,
    ) -> LiveResult<bool> {
        let Some(container) = self.inspect_named(name, run_id, expected_id)? else {
            return Ok(false);
        };
        let output = self.run(&["rm", "-f", &container.id], Duration::from_secs(60))?;
        if !output.success() {
            let stderr = output.stderr.to_ascii_lowercase();
            if !(stderr.contains("no such object") || stderr.contains("no such container")) {
                return Err(LiveError::Cleanup(
                    "owned broker container removal failed".to_owned(),
                ));
            }
        }
        let deadline = clock.monotonic_ms() + 10_000;
        while clock.monotonic_ms() < deadline {
            if !self.inspect_id_exists(&container.id)? {
                return Ok(true);
            }
            clock.sleep_ms(100);
        }
        Err(LiveError::Cleanup(
            "owned broker container absence was not confirmed".to_owned(),
        ))
    }

    pub fn stop_owned(
        &self,
        name: &str,
        run_id: &str,
        expected_id: Option<&str>,
    ) -> LiveResult<()> {
        let Some(container) = self.inspect_named(name, run_id, expected_id)? else {
            return Err(LiveError::Cleanup(
                "owned broker container is missing".to_owned(),
            ));
        };
        let output = self.run(&["stop", &container.id], Duration::from_secs(60))?;
        if !output.success() {
            return Err(LiveError::Cleanup(
                "owned broker container failed to stop".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn start_owned(
        &self,
        name: &str,
        run_id: &str,
        expected_id: Option<&str>,
    ) -> LiveResult<()> {
        let Some(container) = self.inspect_named(name, run_id, expected_id)? else {
            return Err(LiveError::Cleanup(
                "owned broker container is missing".to_owned(),
            ));
        };
        let output = self.run(&["start", &container.id], Duration::from_secs(60))?;
        if !output.success() {
            return Err(LiveError::Cleanup(
                "owned broker container failed to start".to_owned(),
            ));
        }
        Ok(())
    }
}

fn parse_published_port(output: &str) -> Option<u16> {
    output.lines().find_map(|line| {
        let address = line.trim();
        if address.is_empty() {
            return None;
        }
        address.rsplit(':').next()?.parse().ok()
    })
}

pub fn process_matches(
    pid: u32,
    binary: &str,
    http_addr: &str,
    process: &dyn ProcessControl,
) -> bool {
    if binary.is_empty() || http_addr.is_empty() {
        return false;
    }
    let command = process.command(pid);
    command.contains(binary) && command.contains("connect-serve") && command.contains(http_addr)
}

pub fn terminate_pid(pid: u32, pgid: u32, deps: &HarnessDeps) -> LiveResult<()> {
    if !deps.process.alive(pid) {
        return Ok(());
    }
    deps.process
        .signal_group(pgid, Signal::Terminate)
        .map_err(|error| LiveError::Cleanup(format!("engine termination failed: {error}")))?;
    let term_deadline = deps.clock.monotonic_ms() + ENGINE_TERM_GRACE_MS;
    while deps.clock.monotonic_ms() < term_deadline {
        if !deps.process.alive(pid) {
            return Ok(());
        }
        deps.clock.sleep_ms(50);
    }
    deps.process
        .signal_group(pgid, Signal::Kill)
        .map_err(|error| LiveError::Cleanup(format!("engine kill failed: {error}")))?;
    let kill_deadline = deps.clock.monotonic_ms() + ENGINE_KILL_GRACE_MS;
    while deps.clock.monotonic_ms() < kill_deadline {
        if !deps.process.alive(pid) {
            return Ok(());
        }
        deps.clock.sleep_ms(50);
    }
    if deps.process.alive(pid) {
        return Err(LiveError::Cleanup(format!(
            "engine process {pid} did not exit after SIGKILL"
        )));
    }
    Ok(())
}

pub fn stop_engine_record(record: &LiveRunRecord, deps: &HarnessDeps) -> LiveResult<()> {
    let Some(pid) = record.engine_pid else {
        return Ok(());
    };
    if pid == 0 || !deps.process.alive(pid) {
        return Ok(());
    }
    let binary = record.binary.as_str();
    let http_addr = record.http_addr.as_deref().unwrap_or_default();
    if process_matches(pid, binary, http_addr, deps.process.as_ref()) {
        terminate_pid(pid, record.engine_pgid.unwrap_or(pid), deps)?;
    }
    Ok(())
}

struct FileLock {
    file: File,
}

impl FileLock {
    fn acquire(path: &Path, clock: &dyn Clock) -> LiveResult<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        let deadline = clock.monotonic_ms() + LOCK_TIMEOUT_MS;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { file }),
                Err(_) if clock.monotonic_ms() >= deadline => {
                    return Err(LiveError::Cleanup("cleanup lock timed out".to_owned()));
                }
                Err(_) => clock.sleep_ms(50),
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

pub async fn cleanup_existing_record(
    record: &mut LiveRunRecord,
    env: &BTreeMap<String, String>,
    deps: &HarnessDeps,
) -> LiveResult<()> {
    if !record.engine_enabled {
        return Ok(());
    }
    if record.before_digest.is_empty() {
        return Ok(());
    }
    let url = env
        .get(NATS_URL_ENV)
        .cloned()
        .or_else(|| record.nats_url.clone())
        .ok_or_else(|| LiveError::Cleanup("existing broker address is missing".to_owned()))?;
    let credentials = load_credentials(&url, env.get(CREDS_ENV).map(String::as_str))?;
    let nc = deps
        .broker
        .connect(&url, credentials.as_ref())
        .await
        .map_err(LiveError::Cleanup)?;
    if let Some(probe) = record.probe_stream.clone() {
        delete_stream(nc.as_ref(), &probe).await?;
        record.probe_stream = None;
    }
    let before_streams: BTreeSet<String> = record.before_streams.iter().cloned().collect();
    let current_streams = list_streams(nc.as_ref()).await?;
    let mut removed = Vec::new();
    for name in &current_streams {
        if !before_streams.contains(name) && ENGINE_STREAM_NAMES.contains(&name.as_str()) {
            delete_stream(nc.as_ref(), name).await?;
            removed.push(format!("stream {name}"));
        }
    }
    record.broker_resources_removed = removed;
    let final_snapshot = snapshot_account(nc.as_ref()).await?;
    if snapshot_digest(&final_snapshot) != record.before_digest {
        return Err(LiveError::Cleanup(
            "existing broker state changed during the run: account snapshot differs".to_owned(),
        ));
    }
    Ok(())
}

async fn cleanup_record(
    record: &mut LiveRunRecord,
    env: &BTreeMap<String, String>,
    deps: &HarnessDeps,
) -> LiveResult<()> {
    stop_engine_record(record, deps)?;
    match record.profile {
        Profile::Disposable => {
            let create_attempted = record.watchdog_pid.is_some();
            if let Some(name) = record.container_name.clone().filter(|_| create_attempted) {
                let docker = Docker {
                    cli: env
                        .get(DOCKER_ENV)
                        .filter(|value| !value.is_empty())
                        .cloned()
                        .unwrap_or_else(|| "docker".to_owned()),
                    commands: deps.commands.clone(),
                };
                docker.remove_owned(
                    &name,
                    &record.run_id,
                    record.container_id.as_deref(),
                    deps.clock.as_ref(),
                )?;
            }
            Ok(())
        }
        Profile::Existing => cleanup_existing_record(record, env, deps).await,
    }
}

struct CleanupState {
    record: LiveRunRecord,
    record_path: PathBuf,
    env: BTreeMap<String, String>,
    deps: HarnessDeps,
    engine_child: Option<tokio::process::Child>,
    watchdog_child: Option<tokio::process::Child>,
}

async fn reap_watchdog(state: &mut CleanupState) -> LiveResult<()> {
    let Some(mut child) = state.watchdog_child.take() else {
        return Ok(());
    };
    let deadline = state.deps.clock.monotonic_ms() + WATCHDOG_EXIT_TIMEOUT_MS;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => {}
            Err(error) => return Err(LiveError::Cleanup(format!("watchdog wait failed: {error}"))),
        }
        if state.deps.clock.monotonic_ms() >= deadline {
            let _ = child.start_kill();
            reap_child(&mut child).await;
            return Ok(());
        }
        state.deps.clock.sleep_ms(50);
    }
}

async fn cleanup_state(mut state: CleanupState, reap: bool) -> LiveResult<()> {
    let lock_path = append_suffix(&state.record_path, ".lock");
    let lock = FileLock::acquire(&lock_path, state.deps.clock.as_ref())?;
    let mut record = read_run_record(&state.record_path).unwrap_or_else(|| state.record.clone());
    let result = if record.cleanup_complete {
        Ok(())
    } else {
        let result = cleanup_record(&mut record, &state.env, &state.deps).await;
        if result.is_ok() {
            if let Some(mut child) = state.engine_child.take() {
                reap_child(&mut child).await;
            }
        }
        record.cleanup_attempts = record.cleanup_attempts.saturating_add(1);
        record.cleanup_complete = result.is_ok();
        record.phase = if result.is_ok() {
            "cleaned".to_owned()
        } else {
            "cleanup-failed".to_owned()
        };
        let write_result = write_run_record(&state.record_path, &record);
        match (result, write_result) {
            (Err(error), _) => Err(error),
            (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    };
    drop(lock);
    if result.is_ok() {
        if reap {
            reap_watchdog(&mut state).await?;
        }
        if let Some(directory) = record.run_directory {
            match fs::remove_dir_all(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(LiveError::Cleanup(error.to_string())),
            }
        }
    }
    result
}

#[derive(Debug, Clone)]
pub struct LiveEngine {
    pub run_id: String,
    pub profile: Profile,
    pub nats_url: String,
    pub http_url: String,
    pub http_addr: String,
    pub binary: String,
    pub record_path: PathBuf,
    pub log_path: PathBuf,
    pub container_name: Option<String>,
    pub container_id: Option<String>,
    pub engine_pid: Option<u32>,
}

struct RecordLocation {
    path: PathBuf,
    owned: bool,
    directory: Option<PathBuf>,
}

fn record_location(options: &HarnessOptions, run_id: &str) -> LiveResult<RecordLocation> {
    let configured = options
        .record_path
        .clone()
        .or_else(|| options.env.get(RECORD_ENV).map(PathBuf::from));
    if let Some(path) = configured {
        let path = if path.is_dir() {
            path.join(format!("{run_id}.json"))
        } else {
            path
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        return Ok(RecordLocation {
            path,
            owned: false,
            directory: None,
        });
    }
    let directory = std::env::temp_dir().join(format!("{CONTAINER_PREFIX}{run_id}"));
    fs::create_dir_all(&directory)?;
    Ok(RecordLocation {
        path: directory.join(format!("{run_id}.json")),
        owned: true,
        directory: Some(directory),
    })
}

pub struct LiveHarness {
    pub run_id: String,
    pub profile: Profile,
    pub record_path: PathBuf,
    pub record_directory_owned: bool,
    pub env: BTreeMap<String, String>,
    pub deps: HarnessDeps,
    record: LiveRunRecord,
    extra_args: Vec<String>,
    engine_child: Option<tokio::process::Child>,
    watchdog_child: Option<tokio::process::Child>,
    closed: bool,
}

impl std::fmt::Debug for LiveHarness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveHarness")
            .field("run_id", &self.run_id)
            .field("profile", &self.profile)
            .field("record_path", &self.record_path)
            .field("record", &self.record)
            .finish()
    }
}

impl LiveHarness {
    fn new(options: HarnessOptions) -> LiveResult<Self> {
        let now = options.deps.clock.now_ms();
        let run_id = options
            .run_id
            .clone()
            .unwrap_or_else(|| new_run_id(now, std::process::id(), rand::random::<u64>()));
        let profile = if options
            .env
            .get(NATS_URL_ENV)
            .is_some_and(|value| !value.is_empty())
        {
            Profile::Existing
        } else {
            Profile::Disposable
        };
        let location = record_location(&options, &run_id)?;
        let binary = options
            .env
            .get(BINARY_ENV)
            .filter(|value| !value.is_empty())
            .cloned()
            .unwrap_or_else(|| default_binary().display().to_string());
        let nats_url = options
            .env
            .get(NATS_URL_ENV)
            .filter(|value| !value.is_empty())
            .map(|url| redact_url(url));
        let record = LiveRunRecord {
            run_id: run_id.clone(),
            profile,
            parent_pid: std::process::id(),
            created_at_ms: now,
            container_name: (profile == Profile::Disposable).then(|| container_name(&run_id)),
            binary,
            nats_url,
            engine_enabled: options.engine,
            phase: "new".to_owned(),
            record_directory_owned: location.owned,
            run_directory: location
                .directory
                .as_ref()
                .map(|directory| directory.display().to_string()),
            ..LiveRunRecord::default()
        };
        let harness = Self {
            run_id,
            profile,
            record_path: location.path,
            record_directory_owned: location.owned,
            env: options.env,
            deps: options.deps,
            record,
            extra_args: options.extra_args,
            engine_child: None,
            watchdog_child: None,
            closed: false,
        };
        harness.write_record()?;
        Ok(harness)
    }

    pub async fn start(options: HarnessOptions) -> LiveResult<Option<Self>> {
        let required = env_flag(&options.env, REQUIRED_ENV);
        let mut harness = Self::new(options)?;
        if let Err(error) = harness.start_inner().await {
            harness.cleanup_now().await?;
            if error.is_prerequisite() && !required {
                eprintln!("SKIP: {error}");
                return Ok(None);
            }
            return Err(error);
        }
        Ok(Some(harness))
    }

    pub async fn start_or_skip(options: HarnessOptions) -> Option<Self> {
        match Self::start(options).await {
            Ok(harness) => harness,
            Err(error) => panic!("{error}"),
        }
    }

    pub fn record(&self) -> &LiveRunRecord {
        &self.record
    }

    pub fn engine(&self) -> LiveEngine {
        let http_addr = self.record.http_addr.clone().unwrap_or_default();
        LiveEngine {
            run_id: self.run_id.clone(),
            profile: self.profile,
            nats_url: self.record.nats_url.clone().unwrap_or_default(),
            http_url: format!("http://{http_addr}"),
            http_addr,
            binary: self.record.binary.clone(),
            record_path: self.record_path.clone(),
            log_path: append_suffix(&self.record_path, ".engine.log"),
            container_name: self.record.container_name.clone(),
            container_id: self.record.container_id.clone(),
            engine_pid: self.record.engine_pid,
        }
    }

    pub fn nats_url(&self) -> &str {
        self.record.nats_url.as_deref().unwrap_or_default()
    }

    pub fn http_addr(&self) -> &str {
        self.record.http_addr.as_deref().unwrap_or_default()
    }

    pub fn http_url(&self) -> String {
        format!("http://{}", self.http_addr())
    }

    fn write_record(&self) -> LiveResult<()> {
        write_run_record(&self.record_path, &self.record)
    }

    fn docker(&self) -> Docker {
        Docker {
            cli: self
                .env
                .get(DOCKER_ENV)
                .filter(|value| !value.is_empty())
                .cloned()
                .unwrap_or_else(|| "docker".to_owned()),
            commands: self.deps.commands.clone(),
        }
    }

    fn credentials(&self) -> LiveResult<Option<Credentials>> {
        let url = self
            .env
            .get(NATS_URL_ENV)
            .cloned()
            .or_else(|| self.record.nats_url.clone())
            .unwrap_or_default();
        load_credentials(&url, self.env.get(CREDS_ENV).map(String::as_str))
    }

    async fn start_inner(&mut self) -> LiveResult<()> {
        let binary = if self.record.engine_enabled {
            let binary = resolve_engine_binary(&self.env)?;
            self.record.binary = binary.display().to_string();
            self.write_record()?;
            Some(binary)
        } else {
            None
        };
        match self.profile {
            Profile::Disposable => self.start_disposable(binary).await,
            Profile::Existing => self.start_existing(binary).await,
        }
    }

    async fn start_disposable(&mut self, binary: Option<PathBuf>) -> LiveResult<()> {
        self.docker().require_available()?;
        self.record.phase = "starting-broker".to_owned();
        self.write_record()?;
        self.start_watchdog()?;

        let image = self
            .env
            .get(IMAGE_ENV)
            .filter(|value| !value.is_empty())
            .cloned()
            .unwrap_or_else(|| DEFAULT_IMAGE.to_owned());
        let name = self
            .record
            .container_name
            .clone()
            .unwrap_or_else(|| container_name(&self.run_id));
        self.record.phase = "creating-broker".to_owned();
        self.write_record()?;
        let id = self.docker().create_broker(&name, &self.run_id, &image)?;
        self.record.container_id = Some(id.clone());
        self.write_record()?;
        let port = self.docker().broker_port(&id)?;
        let nats_url = format!("nats://127.0.0.1:{port}");
        self.record.broker_port = Some(port);
        self.record.nats_url = Some(nats_url.clone());
        self.write_record()?;
        self.wait_for_jetstream(&nats_url, None, "broker container did not become ready")
            .await?;
        if let Some(binary) = binary {
            self.spawn_engine(&binary).await?;
            let snapshot = self
                .wait_for_engine_resources(&nats_url, None, REASON_ENGINE_START)
                .await?;
            self.record.broker_resources = engine_resources(&snapshot);
            self.write_record()?;
        }
        self.record.phase = "ready".to_owned();
        self.write_record()?;
        Ok(())
    }

    async fn start_existing(&mut self, binary: Option<PathBuf>) -> LiveResult<()> {
        let url = self
            .env
            .get(NATS_URL_ENV)
            .filter(|value| !value.is_empty())
            .cloned()
            .ok_or_else(|| LiveError::Prerequisite(REASON_BROKER_UNREACHABLE.to_owned()))?;
        let credentials = self.credentials()?;
        self.record.nats_url = Some(redact_url(&url));
        self.record.credentials_source = Some(if self.env.contains_key(CREDS_ENV) {
            "file".to_owned()
        } else if credentials.is_some() {
            "url".to_owned()
        } else {
            "anonymous".to_owned()
        });
        self.record.phase = "checking-broker".to_owned();
        self.write_record()?;

        let Some(binary) = binary else {
            self.check_existing_reachable(&url, credentials.as_ref())
                .await?;
            self.record.phase = "ready".to_owned();
            self.write_record()?;
            return Ok(());
        };

        if credentials.is_none() && !env_flag(&self.env, ANONYMOUS_ENV) {
            return Err(LiveError::Prerequisite(REASON_ISOLATION_CONFIG.to_owned()));
        }
        let before = self
            .snapshot_existing(&url, credentials.as_ref(), "broker unreachable")
            .await?;
        let found = engine_resources(&before);
        if !found.is_empty() {
            return Err(LiveError::Prerequisite(format!(
                "isolation not satisfiable: broker account already has engine resources ({}); supply a dedicated broker account via {NATS_URL_ENV}",
                found.join(", ")
            )));
        }
        self.record.before_streams = before.streams.keys().cloned().collect();
        self.record.before_consumers = before
            .streams
            .iter()
            .map(|(name, stream)| (name.clone(), stream.consumers.keys().cloned().collect()))
            .collect();
        self.record.before_digest = snapshot_digest(&before);
        self.record.phase = "starting-watchdog".to_owned();
        self.write_record()?;
        self.start_watchdog()?;

        if credentials.is_some() {
            self.verify_engine_account(&url, credentials.as_ref())
                .await?;
            let after_probe = self
                .snapshot_existing(
                    &url,
                    credentials.as_ref(),
                    "isolation not satisfiable: cannot inspect broker account after its probe",
                )
                .await?;
            if snapshot_digest(&after_probe) != self.record.before_digest {
                return Err(LiveError::Isolation(
                    "isolation not satisfiable: account probe changed broker state".to_owned(),
                ));
            }
        }

        self.record.phase = "starting-engine".to_owned();
        self.write_record()?;
        self.spawn_engine(&binary).await?;
        let snapshot = self
            .wait_for_engine_resources(
                &url,
                credentials.as_ref(),
                "isolation not satisfiable: engine did not create its resources in the supplied broker account",
            )
            .await?;
        self.record.broker_resources = engine_resources(&snapshot);
        self.record.phase = "ready".to_owned();
        self.write_record()?;
        Ok(())
    }

    async fn check_existing_reachable(
        &self,
        url: &str,
        credentials: Option<&Credentials>,
    ) -> LiveResult<()> {
        let nc = self
            .deps
            .broker
            .connect(url, credentials)
            .await
            .map_err(|_| LiveError::Prerequisite(REASON_BROKER_UNREACHABLE.to_owned()))?;
        let response = nc
            .request("$JS.API.INFO", json!({}))
            .await
            .map_err(|_| LiveError::Prerequisite(REASON_BROKER_UNREACHABLE.to_owned()))?;
        if api_failed(&response) {
            return Err(LiveError::Prerequisite(
                REASON_BROKER_UNREACHABLE.to_owned(),
            ));
        }
        Ok(())
    }

    async fn snapshot_existing(
        &self,
        url: &str,
        credentials: Option<&Credentials>,
        context: &str,
    ) -> LiveResult<AccountSnapshot> {
        let nc = self
            .deps
            .broker
            .connect(url, credentials)
            .await
            .map_err(|_| LiveError::Prerequisite(REASON_BROKER_UNREACHABLE.to_owned()))?;
        snapshot_account(nc.as_ref()).await.map_err(|error| {
            if error.is_prerequisite() {
                LiveError::Isolation(format!("{context}: {}", error.reason()))
            } else {
                error
            }
        })
    }

    async fn verify_engine_account(
        &mut self,
        url: &str,
        credentials: Option<&Credentials>,
    ) -> LiveResult<()> {
        let credentials = credentials.ok_or_else(|| {
            LiveError::Isolation("isolation not satisfiable: credentials are missing".to_owned())
        })?;
        let marker = format!("{CONTAINER_PREFIX}probe-{}", self.run_id);
        self.record.probe_stream = Some(marker.clone());
        self.record.phase = "checking-account".to_owned();
        self.write_record()?;
        let nc = self
            .deps
            .broker
            .connect(url, Some(credentials))
            .await
            .map_err(|_| LiveError::Prerequisite(REASON_BROKER_UNREACHABLE.to_owned()))?;
        let created = nc
            .request(
                &format!("$JS.API.STREAM.CREATE.{marker}"),
                json!({
                    "name": marker,
                    "subjects": [format!("{marker}.probe")],
                    "storage": "memory"
                }),
            )
            .await
            .map_err(LiveError::Isolation)?;
        if api_failed(&created) {
            return Err(LiveError::Isolation(
                "isolation not satisfiable: cannot create account probe".to_owned(),
            ));
        }
        let check = async {
            let anonymous = self
                .deps
                .broker
                .connect(&redact_url(url), None)
                .await
                .map_err(|_| {
                    LiveError::Isolation(
                        "isolation not satisfiable: engine cannot connect without broker credentials; configure the broker's no_auth_user to map anonymous clients to the dedicated account"
                            .to_owned(),
                    )
                })?;
            let streams = list_streams(anonymous.as_ref()).await?;
            if !streams.contains(&marker) {
                return Err(LiveError::Isolation(
                    "isolation not satisfiable: engine would use a different broker account; map the broker's no_auth_user to the dedicated account"
                        .to_owned(),
                ));
            }
            Ok(())
        }
        .await;
        let deleted = nc
            .request(&format!("$JS.API.STREAM.DELETE.{marker}"), json!({}))
            .await
            .map_err(LiveError::Isolation)?;
        if check.is_ok()
            && api_failed(&deleted)
            && deleted.get("success") != Some(&Value::Bool(true))
        {
            return Err(LiveError::Isolation(
                "isolation not satisfiable: cannot remove account probe".to_owned(),
            ));
        }
        check?;
        self.record.probe_stream = None;
        self.write_record()?;
        Ok(())
    }

    fn start_watchdog(&mut self) -> LiveResult<()> {
        if self.watchdog_child.is_some() || self.record.watchdog_pid.is_some() {
            return Ok(());
        }
        self.record.phase = "starting-watchdog".to_owned();
        self.write_record()?;
        let log_path = append_suffix(&self.record_path, ".watchdog.log");
        let spawned = self
            .deps
            .spawner
            .spawn_watchdog(&self.record_path, std::process::id(), &log_path, &self.env)
            .map_err(|error| LiveError::Internal(format!("watchdog failed to start: {error}")))?;
        self.record.watchdog_pid = Some(spawned.pid);
        self.write_record()?;
        self.watchdog_child = spawned.child;
        Ok(())
    }

    /// Starts the engine. The engine is a separate process that binds its own
    /// port, so a port picked by `free_port` can be taken by someone else before
    /// the engine binds it. When the harness picked the port, a failed start is
    /// retried on a fresh port; a pinned address (an engine restart) is tried once
    /// because clients already hold its URL.
    async fn spawn_engine(&mut self, binary: &Path) -> LiveResult<()> {
        let pinned = self.record.http_addr.is_some();
        let attempts = if pinned { 1 } else { ENGINE_START_ATTEMPTS };
        let mut last = None;
        for _ in 0..attempts {
            match self.spawn_engine_once(binary).await {
                Ok(()) => return Ok(()),
                Err(error @ LiveError::Prerequisite(_)) => {
                    self.abandon_engine_attempt().await;
                    if !pinned {
                        self.record.http_addr = None;
                    }
                    last = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last.unwrap_or_else(|| LiveError::Internal("no engine start attempt ran".to_owned())))
    }

    async fn abandon_engine_attempt(&mut self) {
        let _ = stop_engine_record(&self.record, &self.deps);
        if let Some(mut child) = self.engine_child.take() {
            let _ = child.start_kill();
            reap_child(&mut child).await;
        }
        self.record.engine_pid = None;
        self.record.engine_pgid = None;
    }

    async fn spawn_engine_once(&mut self, binary: &Path) -> LiveResult<()> {
        let http_addr = self
            .record
            .http_addr
            .clone()
            .map_or_else(|| free_port().map(|port| format!("127.0.0.1:{port}")), Ok)
            .map_err(|error| {
                LiveError::Internal(format!("could not reserve an engine HTTP port: {error}"))
            })?;
        self.record.http_addr = Some(http_addr.clone());
        self.record.engine_pid = None;
        self.record.engine_pgid = None;
        self.record.phase = "starting-engine".to_owned();
        self.write_record()?;
        let args = vec![
            "connect-serve".to_owned(),
            "--nats-url".to_owned(),
            self.record.nats_url.clone().unwrap_or_default(),
            "--http-addr".to_owned(),
            http_addr.clone(),
            "--partitions".to_owned(),
            "1".to_owned(),
        ]
        .into_iter()
        .chain(self.extra_args.iter().cloned())
        .collect::<Vec<_>>();
        let cwd = std::env::current_dir()?;
        let log_path = append_suffix(&self.record_path, ".engine.log");
        let log_offset = fs::metadata(&log_path).map_or(0, |metadata| metadata.len());
        let spawned = self
            .deps
            .spawner
            .spawn_engine(binary, &args, &cwd, &log_path)
            .map_err(|error| LiveError::Prerequisite(format!("{REASON_ENGINE_START}: {error}")))?;
        self.record.engine_pid = Some(spawned.pid);
        self.record.engine_pgid = Some(spawned.pgid);
        self.record.phase = "engine-started".to_owned();
        self.write_record()?;
        self.engine_child = spawned.child;

        let deadline = self.deps.clock.monotonic_ms() + 30_000;
        loop {
            if engine_logged_ready(&log_path, log_offset) {
                return Ok(());
            }
            if let Some(child) = self.engine_child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(LiveError::Prerequisite(format!(
                        "{REASON_ENGINE_START}: exit status {status}"
                    )));
                }
            }
            if self.deps.clock.monotonic_ms() >= deadline {
                return Err(LiveError::Prerequisite(format!(
                    "{REASON_ENGINE_START}: HTTP listener did not open"
                )));
            }
            self.deps.clock.sleep_ms(50);
        }
    }

    async fn wait_for_jetstream(
        &self,
        url: &str,
        credentials: Option<&Credentials>,
        context: &str,
    ) -> LiveResult<()> {
        let deadline = self.deps.clock.monotonic_ms() + 60_000;
        let mut last = String::new();
        while self.deps.clock.monotonic_ms() < deadline {
            match self.deps.broker.connect(url, credentials).await {
                Ok(nc) => match nc.request("$JS.API.INFO", json!({})).await {
                    Ok(response) if !api_failed(&response) => return Ok(()),
                    Ok(_) => last = "JetStream is not ready".to_owned(),
                    Err(error) => last = error,
                },
                Err(error) => last = error,
            }
            self.deps.clock.sleep_ms(100);
        }
        Err(LiveError::Prerequisite(format!("{context}: {last}")))
    }

    async fn wait_for_engine_resources(
        &self,
        url: &str,
        credentials: Option<&Credentials>,
        reason: &str,
    ) -> LiveResult<AccountSnapshot> {
        let deadline = self.deps.clock.monotonic_ms() + 30_000;
        let mut last = None;
        while self.deps.clock.monotonic_ms() < deadline {
            match self
                .deps
                .broker
                .connect(url, credentials)
                .await
                .map_err(LiveError::Isolation)
            {
                Ok(nc) => match snapshot_account(nc.as_ref()).await {
                    Ok(snapshot) => {
                        let ready = ENGINE_STREAM_NAMES
                            .iter()
                            .all(|name| snapshot.streams.contains_key(*name));
                        if ready {
                            return Ok(snapshot);
                        }
                        last = Some(format!(
                            "missing {}",
                            ENGINE_STREAM_NAMES
                                .iter()
                                .filter(|name| !snapshot.streams.contains_key(**name))
                                .copied()
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                    Err(error) => last = Some(error.reason().to_owned()),
                },
                Err(error) => last = Some(error.reason().to_owned()),
            }
            self.deps.clock.sleep_ms(100);
        }
        Err(LiveError::Prerequisite(format!(
            "{reason}: {}",
            last.unwrap_or_else(|| "engine resources did not appear".to_owned())
        )))
    }

    pub async fn stop_engine(&mut self) -> LiveResult<()> {
        stop_engine_record(&self.record, &self.deps)?;
        if let Some(mut child) = self.engine_child.take() {
            reap_child(&mut child).await;
        }
        self.record.engine_pid = None;
        self.record.engine_pgid = None;
        self.record.phase = "engine-stopped".to_owned();
        self.write_record()?;
        Ok(())
    }

    pub async fn start_engine(&mut self) -> LiveResult<()> {
        let binary = PathBuf::from(&self.record.binary);
        self.spawn_engine(&binary).await
    }

    pub async fn restart_engine(&mut self) -> LiveResult<()> {
        self.stop_engine().await?;
        self.start_engine().await
    }

    pub async fn stop_broker(&mut self) -> LiveResult<()> {
        if self.profile != Profile::Disposable {
            return Err(LiveError::Internal(
                "an existing broker is not owned by the harness".to_owned(),
            ));
        }
        let name = self
            .record
            .container_name
            .clone()
            .ok_or_else(|| LiveError::Cleanup("broker container is missing".to_owned()))?;
        self.docker()
            .stop_owned(&name, &self.run_id, self.record.container_id.as_deref())
    }

    pub async fn start_broker(&mut self) -> LiveResult<()> {
        if self.profile != Profile::Disposable {
            return Err(LiveError::Internal(
                "an existing broker is not owned by the harness".to_owned(),
            ));
        }
        let name = self
            .record
            .container_name
            .clone()
            .ok_or_else(|| LiveError::Cleanup("broker container is missing".to_owned()))?;
        self.docker()
            .start_owned(&name, &self.run_id, self.record.container_id.as_deref())?;
        if let Some(url) = self.record.nats_url.clone() {
            self.wait_for_jetstream(&url, None, "broker container did not become ready")
                .await?;
        }
        Ok(())
    }

    fn take_cleanup_state(&mut self) -> CleanupState {
        CleanupState {
            record: self.record.clone(),
            record_path: self.record_path.clone(),
            env: self.env.clone(),
            deps: self.deps.clone(),
            engine_child: self.engine_child.take(),
            watchdog_child: self.watchdog_child.take(),
        }
    }

    async fn cleanup_now(&mut self) -> LiveResult<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let state = self.take_cleanup_state();
        cleanup_state(state, true).await
    }

    pub async fn close(mut self) -> LiveResult<()> {
        self.cleanup_now().await
    }
}

impl Drop for LiveHarness {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let state = self.take_cleanup_state();
        std::thread::spawn(move || {
            if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                let _ = runtime.block_on(cleanup_state(state, true));
            }
        });
    }
}

fn free_port() -> io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// Waits for a child to exit, but never longer than `CHILD_REAP_TIMEOUT`.
async fn reap_child(child: &mut tokio::process::Child) {
    if tokio::time::timeout(CHILD_REAP_TIMEOUT, child.wait())
        .await
        .is_err()
    {
        let _ = child.start_kill();
    }
}

/// True when the engine appended its start-up banner to its log after `offset`.
/// The banner is printed only once the engine has bound its own HTTP listener,
/// so unlike a TCP connect it cannot be satisfied by another process that took
/// the port.
fn engine_logged_ready(log_path: &Path, offset: u64) -> bool {
    let Ok(mut file) = File::open(log_path) else {
        return false;
    };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return false;
    }
    let mut text = String::new();
    file.take(MAX_ENGINE_LOG_SCAN_BYTES)
        .read_to_string(&mut text)
        .is_ok()
        && text.contains(ENGINE_READY_BANNER)
}

pub async fn watchdog_main(
    record_path: PathBuf,
    parent_pid: u32,
    deps: HarnessDeps,
    env: BTreeMap<String, String>,
) -> i32 {
    let parent_pid = if parent_pid == 0 {
        read_run_record(&record_path)
            .map(|record| record.parent_pid)
            .unwrap_or(0)
    } else {
        parent_pid
    };
    loop {
        let Some(record) = read_run_record(&record_path) else {
            return 0;
        };
        if record.cleanup_complete {
            return 0;
        }
        if !deps.process.alive(parent_pid) {
            break;
        }
        deps.clock.sleep_ms(WATCHDOG_POLL_MS);
        tokio::task::yield_now().await;
    }
    let Some(record) = read_run_record(&record_path) else {
        return 0;
    };
    let state = CleanupState {
        record,
        record_path,
        env,
        deps,
        engine_child: None,
        watchdog_child: None,
    };
    match cleanup_state(state, false).await {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

pub fn watchdog_entry() -> i32 {
    let Some(record_path) = std::env::var_os(WATCHDOG_RECORD_ENV) else {
        return 0;
    };
    let parent_pid = std::env::var(WATCHDOG_PARENT_ENV)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let env = std::env::vars().collect();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => return 1,
    };
    runtime.block_on(watchdog_main(
        PathBuf::from(record_path),
        parent_pid,
        HarnessDeps::default(),
        env,
    ))
}
