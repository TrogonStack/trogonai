#![cfg(any(target_os = "linux", target_os = "macos"))]

//! A command started after a runtime binding sees the sentinel in its environment, over a real NATS server, and never
//! the real value. A process that was already running does not see the binding.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use serde_json::{Value, json};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{DomainPattern, InjectHosts, LeaseId, TerminalOutput, TerminalResponse};
use trogon_sandbox_egress_proxy::runtime_environment::RuntimeEnvironmentResponder;
use trogon_sandbox_egress_proxy::{RuntimeBindings, SecretSubstitution};
use trogon_sandbox_protocol::{RealValue, SentinelRegistry, TerminalReplayRing, terminal_output_bytes};
use trogon_sandbox_subprocess_worker::isolation::PassthroughBackend;
use trogon_sandbox_subprocess_worker::isolation::resource_limits::ResourceLimits;
use trogon_sandbox_subprocess_worker::runtime_environment::NatsRuntimeEnvironment;
use trogon_sandbox_subprocess_worker::terminal::{FrameSink, SubprocessTerminals};
use trogon_sandbox_subprocess_worker::{EgressPolicy, LaunchSpec};

type TestResult = Result<(), Box<dyn Error>>;

const REAL: &str = "sk-live-runtime-real-value-0123456789";
const WAIT: Duration = Duration::from_secs(15);

#[derive(Default)]
struct Collect {
    frames: Mutex<Vec<(String, TerminalOutput)>>,
    changed: tokio::sync::Notify,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait]
impl FrameSink for Collect {
    async fn publish(&self, subject: String, payload: Bytes) {
        if let Ok(frame) = serde_json::from_slice(&payload) {
            locked(&self.frames).push((subject, frame));
            self.changed.notify_waiters();
        }
    }
}

impl Collect {
    fn text(&self, terminal: &str) -> String {
        let subject = format!("sandbox.terminal.out.{terminal}");
        let bytes: Vec<u8> = locked(&self.frames)
            .iter()
            .filter(|(s, _)| *s == subject)
            .filter_map(|(_, frame)| terminal_output_bytes(frame))
            .flatten()
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    async fn wait_for(&self, what: &str, done: impl Fn(&Self) -> bool) -> TestResult {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let changed = self.changed.notified();
            if done(self) {
                return Ok(());
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return Err(format!("timed out waiting for {what}").into());
            }
        }
    }
}

fn spec_in(root: &Path) -> LaunchSpec {
    LaunchSpec {
        binary: PathBuf::from("/bin/sleep"),
        args: vec!["60".to_string()],
        env: vec![
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("API_TOKEN".to_string(), "from-lease-start".to_string()),
        ],
        workspace_host_path: root.to_path_buf(),
        workspace_sandbox_path: root.to_path_buf(),
        workspace_readonly: false,
        egress_policy: EgressPolicy::DenyAll,
        extra_binds: vec![],
        user: None,
        limits: ResourceLimits::default(),
        fs_policy: None,
        platform: Default::default(),
        fs_denials: None,
    }
}

fn request(terminal: &str, op: Value) -> Vec<u8> {
    let mut body = json!({ "lease_id": "l1", "terminal_id": terminal });
    if let (Some(fields), Value::Object(op)) = (body.as_object_mut(), op) {
        fields.extend(op);
    }
    body.to_string().into_bytes()
}

fn open(cmd: Value, env: Value) -> Value {
    json!({ "op": "open", "cols": 100, "rows": 30, "cmd": cmd, "env": env })
}

/// Prints only the variables under test, so neither the output nor a failure message carries the host environment
/// that `PassthroughBackend` inherits, then a marker that says the command has finished writing.
const PROBE: &str = "printf 'api=[%s]\\nother=[%s]\\n' \"$API_TOKEN\" \"$OTHER_TOKEN\"; echo probe-done";

fn probe() -> Value {
    json!(["/bin/sh", "-c", PROBE])
}

fn input(text: &str) -> Value {
    json!({ "op": "input", "data": STANDARD.encode(text) })
}

#[tokio::test]
async fn a_command_started_after_a_bind_sees_the_sentinel_and_never_the_real_value() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;

    let substitution = SecretSubstitution::new(Arc::new(SentinelRegistry::new()));
    let hosts = InjectHosts::new(vec![DomainPattern::new("api.example.com")?])?;
    let bindings = Arc::new(RuntimeBindings::new(substitution, hosts));
    let responder = RuntimeEnvironmentResponder::new(Arc::clone(&bindings), LeaseId::new("l1"))
        .start(client.clone())
        .await
        .map_err(|error| error.to_string())?;

    let workspace = tempfile::tempdir()?;
    let root = workspace.path().canonicalize()?;
    let sink = Arc::new(Collect::default());
    let terminals = SubprocessTerminals::with_replay_bytes(
        Arc::clone(&sink) as Arc<dyn FrameSink>,
        TerminalReplayRing::DEFAULT_CAPACITY,
    );
    assert!(terminals.set_runtime_environment(Arc::new(NatsRuntimeEnvironment::new(client.clone()))));
    terminals.register_lease(
        &LeaseId::new("l1"),
        spec_in(&root),
        Arc::new(PassthroughBackend::default()),
    );

    // A shell started before the bind keeps the environment it started with.
    assert!(matches!(
        terminals.handle(&request("early", open(json!([]), json!({})))).await,
        Some(TerminalResponse::Opened { .. })
    ));

    let binding = bindings.bind("k1", "API_TOKEN", "vault-item/1", RealValue::new(REAL.to_owned()))?;
    let other = bindings.bind("k2", "OTHER_TOKEN", "vault-item/2", RealValue::new(REAL.to_owned()))?;
    let sentinel = binding.sentinel().as_str().to_owned();

    assert!(matches!(
        terminals
            .handle(&request("late", open(probe(), json!({ "OTHER_TOKEN": "explicit" }))))
            .await,
        Some(TerminalResponse::Opened { .. })
    ));
    // Wait for the command to finish, not for a partial read of its output.
    sink.wait_for("the probe to finish", |sink| sink.text("late").contains("probe-done"))
        .await?;
    let late = sink.text("late");
    assert!(late.contains(&format!("api=[{sentinel}]")), "late output: {late}");
    // The command's own environment wins over a runtime binding, and a binding wins over the lease start.
    assert!(late.contains("other=[explicit]"), "late output: {late}");
    assert!(!late.contains(other.sentinel().as_str()), "late output: {late}");
    assert!(!late.contains("from-lease-start"), "late output: {late}");
    assert!(!late.contains(REAL), "late output: {late}");

    terminals
        .handle(&request("early", input("echo \"[$API_TOKEN]\"\r")))
        .await;
    sink.wait_for("the early shell's answer", |sink| {
        sink.text("early").contains("[from-lease-start]")
    })
    .await?;
    let early = sink.text("early");
    assert!(!early.contains(&sentinel), "early output: {early}");
    assert!(!early.contains(REAL), "early output: {early}");

    for terminal in ["early", "late"] {
        terminals.handle(&request(terminal, json!({ "op": "close" }))).await;
    }
    responder.abort();
    Ok(())
}

#[tokio::test]
async fn a_lease_without_runtime_bindings_starts_commands_with_its_own_environment() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let workspace = tempfile::tempdir()?;
    let root = workspace.path().canonicalize()?;
    let sink = Arc::new(Collect::default());
    let terminals = SubprocessTerminals::with_replay_bytes(
        Arc::clone(&sink) as Arc<dyn FrameSink>,
        TerminalReplayRing::DEFAULT_CAPACITY,
    );
    terminals.set_runtime_environment(Arc::new(NatsRuntimeEnvironment::new(client)));
    terminals.register_lease(
        &LeaseId::new("l1"),
        spec_in(&root),
        Arc::new(PassthroughBackend::default()),
    );
    terminals.handle(&request("t", open(probe(), json!({})))).await;
    sink.wait_for("the probe to finish", |sink| sink.text("t").contains("probe-done"))
        .await?;
    assert!(sink.text("t").contains("api=[from-lease-start]"));
    Ok(())
}
