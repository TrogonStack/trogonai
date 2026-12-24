//! A port a lease listens on is reachable through the worker's forward, even
//! though the lease's loopback is a network namespace of its own.

#![cfg(target_os = "linux")]

mod support;

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use trogon_sandbox_contract::{GetSandboxDomainResponse, LeaseError, LeaseId, LeaseRequest};
use trogon_sandbox_protocol::Provider;
use trogon_sandbox_subprocess_worker::bridge_io::Connector;
use trogon_sandbox_subprocess_worker::fs_violation::FsDenialSink;
use trogon_sandbox_subprocess_worker::isolation::limits::ResourceLimits;
use trogon_sandbox_subprocess_worker::isolation::{BubblewrapBackend, IsolationBackend};
use trogon_sandbox_subprocess_worker::namespace_bridge::NamespaceConnector;
use trogon_sandbox_subprocess_worker::port_forward::PortForwardRegistry;
use trogon_sandbox_subprocess_worker::{
    EgressPolicy, FuseConfig, IsolationBackendKind, LaunchSpec, SubprocessWorker, WorkerConfig,
};

type TestResult = Result<(), Box<dyn Error>>;

const LEASE_PORT: u16 = 18080;

/// How long the lease's server may take to answer through the forward.
const READY_TIMEOUT: Duration = Duration::from_secs(60);

/// Answers `pong:<request>` to whatever a client sends before it half-closes.
///
/// The worker's probes are abandoned and reset freely on a loaded host, so a connection that dies must cost the
/// server only that connection: one connection per thread, and no socket error ends the process, because the
/// server is the lease's only process and its exit takes the lease's network namespace with it.
///
/// Everything the server learns about its own start goes to `/workspace/server.log`, which the test prints when
/// the server never answers: a forward that resets for the whole wait only says nothing listens behind it, and
/// this says whether the server ran, where, and how it ended.
const SERVER: &str = r#"#!/bin/sh
echo "sourced: pid=$$ path=$PATH python=$(command -v python3) netns=$(readlink /proc/self/ns/net)" >> /workspace/server.log 2>&1
exec python3 -c '
import socket
import sys
import threading

log = open("/workspace/server.log", "a", buffering=1)
sys.stderr = log

def serve(c):
    try:
        data = b""
        while True:
            chunk = c.recv(4096)
            if not chunk:
                break
            data += chunk
        c.sendall(b"pong:" + data)
    except OSError:
        pass
    finally:
        c.close()

s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", 18080))
s.listen(8)
log.write("listening on 127.0.0.1:18080\n")
try:
    while True:
        try:
            c, _ = s.accept()
        except OSError as e:
            log.write("accept failed: %r\n" % (e,))
            continue
        threading.Thread(target=serve, args=(c,), daemon=True).start()
finally:
    log.write("server loop ended\n")
' >> /workspace/server.log 2>&1
"#;

fn tools_available() -> Result<bool, Box<dyn Error>> {
    if support::bwrap().is_none() || support::python3().is_none() {
        return Ok(false);
    }
    bwrap_can_sandbox()
}

/// A host can ship `bwrap` and still forbid the user namespaces it needs. Only
/// that refusal skips the test; any other probe failure is a real failure.
fn bwrap_can_sandbox() -> Result<bool, Box<dyn Error>> {
    let output = std::process::Command::new("bwrap")
        .args(["--unshare-net", "--ro-bind", "/", "/", "true"])
        .output()
        .map_err(|e| format!("bwrap was found but could not be run: {e}"))?;
    if output.status.success() {
        return Ok(true);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lowered = stderr.to_lowercase();
    // bubblewrap words this as "No permissions to creating new namespace, likely
    // because the kernel does not allow non-privileged user namespaces", or as the
    // generic "Creating new namespace failed: Operation not permitted".
    let refused = lowered.contains("no permissions to creat")
        || (lowered.contains("creating new namespace")
            && (lowered.contains("operation not permitted") || lowered.contains("permission denied")));
    if refused {
        eprintln!("skipping: bwrap may not create user namespaces here: {stderr}");
        return Ok(false);
    }
    Err(format!("the bwrap probe failed for a reason other than namespace permission: {stderr}").into())
}

fn lease_request(agent: &Path, workspace: &Path) -> Result<LeaseRequest, serde_json::Error> {
    serde_json::from_value(json!({
        "tenant": "t",
        "provider_pref": ["subprocess"],
        "spec": {
            "image": {
                "kind": "registry",
                "reference": { "registry": "", "repository": agent.to_string_lossy() },
            },
            "workspace": {
                "host_mount": { "path": workspace.to_string_lossy(), "readonly": false },
            },
            // Only the workspace is visible inside the sandbox, so the shell
            // agent sources its server script from there.
            "cpu_seconds": 2,
            "memory_mib": 512,
            "env": { "BASH_ENV": "/workspace/server.sh" },
            "mounts": [],
        },
        "ttl_seconds": 60,
        "idempotency_key": "k",
        "persistent": true,
    }))
}

fn helper_binary() -> PathBuf {
    std::fs::canonicalize(env!("CARGO_BIN_EXE_trogon-sandbox-subprocess-worker"))
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_BIN_EXE_trogon-sandbox-subprocess-worker")))
}

/// Bazel names the worker binary relative to its runfiles root, and the port
/// bridge starts it from inside the lease's namespaces, so the path is made
/// absolute here.
fn worker(root: &Path, agent: PathBuf, forwards: &PortForwardRegistry) -> Result<SubprocessWorker, Box<dyn Error>> {
    Ok(SubprocessWorker::new(WorkerConfig {
        agent_binary_default: agent,
        workspace_root: root.join("workspaces"),
        isolation_backend: IsolationBackendKind::Bubblewrap,
        bwrap_binary_path: None,
        egress_proxy_binary_path: None,
        relay_binary_path: None,
        fuse: FuseConfig {
            enabled: false,
            mount_s3_binary: PathBuf::from("mount-s3"),
            region: String::new(),
            endpoint: None,
            allow_other: false,
        },
    })?
    .with_port_forwards(forwards.clone())
    .with_port_bridge_binary(helper_binary()))
}

/// Writes the server script into a workspace directory and returns it.
fn workspace_with_server(root: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let workspace = root.join("lease-workspace");
    std::fs::create_dir_all(&workspace)?;
    std::fs::write(workspace.join("server.sh"), SERVER)?;
    Ok(workspace)
}

fn netns_of(pid: &str) -> String {
    std::fs::read_link(format!("/proc/{pid}/ns/net"))
        .map_or_else(|e| format!("unreadable ({e})"), |l| l.display().to_string())
}

/// The processes under `pid` with their network namespaces, to compare with the one the server logged.
fn process_tree(pid: u32, depth: usize, out: &mut String) {
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    let _ = writeln!(
        out,
        "{}{pid} {} {}",
        "  ".repeat(depth),
        comm.trim(),
        netns_of(&pid.to_string())
    );
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return;
    };
    let children: BTreeSet<u32> = tasks
        .flatten()
        .flat_map(|task| {
            let list = std::fs::read_to_string(task.path().join("children")).unwrap_or_default();
            list.split_whitespace()
                .filter_map(|c| c.parse::<u32>().ok())
                .collect::<Vec<_>>()
        })
        .collect();
    if depth < 8 {
        for child in children {
            process_tree(child, depth + 1, out);
        }
    }
}

/// A fresh discovery and dial of the lease's port, outside the forward: it separates a forward that holds stale
/// state (this succeeds while the forward fails) from a bridge that cannot reach the server at all.
async fn direct_dial(pid: u32, helper: &Path) -> String {
    let connector = match NamespaceConnector::open_with_helper(pid, helper.to_path_buf()) {
        Ok(connector) => connector,
        Err(e) => return format!("namespace discovery failed: {e}"),
    };
    let mut stream = match connector.connect(LEASE_PORT).await {
        Ok(stream) => stream,
        Err(e) => return format!("bridge connect failed: {:?}: {e}", e.kind()),
    };
    let mut reply = Vec::new();
    let io = async {
        stream.write_all(b"ready").await?;
        stream.shutdown().await?;
        stream.read_to_end(&mut reply).await
    };
    match tokio::time::timeout(Duration::from_secs(10), io).await {
        Ok(Ok(_)) => format!("bridge answered {} bytes", reply.len()),
        Ok(Err(e)) => format!("bridge io failed: {e}"),
        Err(_) => "bridge never answered".to_string(),
    }
}

/// What the lease's server and its process say about themselves, for a failure that otherwise reads only
/// "connection reset".
async fn server_diagnostics(worker: &SubprocessWorker, lease: &LeaseId, workspace: &Path) -> String {
    let log = std::fs::read_to_string(workspace.join("server.log"))
        .unwrap_or_else(|e| format!("server.log could not be read ({e})"));
    let process = match worker.lease_pid(lease).await {
        Some(pid) => {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status"))
                .map(|text| {
                    text.lines()
                        .filter(|l| l.starts_with("State:"))
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_else(|e| format!("/proc/{pid}/status unreadable: {e}"));
            let mut tree = String::new();
            process_tree(pid, 0, &mut tree);
            let dial = direct_dial(pid, &helper_binary()).await;
            format!(
                "lease pid {pid}, {status}; worker netns {}; process tree:\n{tree}direct dial: {dial}",
                netns_of("self")
            )
        }
        None => "the lease is no longer held by the worker".to_string(),
    };
    format!("{process}; server.log:\n{log}")
}

async fn resolve_when_listening(
    worker: &SubprocessWorker,
    workspace: &Path,
    forwards: &PortForwardRegistry,
    lease: &LeaseId,
) -> Result<GetSandboxDomainResponse, Box<dyn Error>> {
    let endpoint = match forwards.resolve(lease, LEASE_PORT).await {
        GetSandboxDomainResponse::Available { endpoint, .. } => endpoint,
        other => return Ok(other),
    };
    // The server needs a moment to bind, longer on a loaded CI host, and a
    // forward to a closed port resets. Probe errors only mean "not yet".
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    let mut last = "no probe finished".to_string();
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, probe_answers(&endpoint)).await {
            Ok(Ok(())) => return Ok(forwards.resolve(lease, LEASE_PORT).await),
            Ok(Err(failure)) => last = failure,
            Err(_) => last = "the last probe was still running at the deadline".to_string(),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let diagnostics = server_diagnostics(worker, lease, workspace).await;
    Err(format!(
        "the lease's server never answered through the forward within {READY_TIMEOUT:?}: {last}; {diagnostics}"
    )
    .into())
}

async fn probe_answers(endpoint: &str) -> Result<(), String> {
    let mut probe = TcpStream::connect(endpoint)
        .await
        .map_err(|e| format!("connect: {e}"))?;
    probe.write_all(b"ready").await.map_err(|e| format!("write: {e}"))?;
    probe.shutdown().await.map_err(|e| format!("shutdown: {e}"))?;
    let mut reply = Vec::new();
    probe.read_to_end(&mut reply).await.map_err(|e| format!("read: {e}"))?;
    if reply == b"pong:ready" {
        Ok(())
    } else {
        Err(format!("unexpected reply of {} bytes", reply.len()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_in_a_bubblewrap_lease_is_reached_through_the_forward() -> TestResult {
    if !tools_available()? {
        return Ok(());
    }
    let root = tempfile::TempDir::new()?;
    let workspace = workspace_with_server(root.path())?;
    let agent = PathBuf::from("/bin/bash");
    let forwards = PortForwardRegistry::new();
    let worker = worker(root.path(), agent.clone(), &forwards)?;
    let lease = LeaseId::new("forward-lease");
    worker.lease(&lease_request(&agent, &workspace)?, &lease).await?;

    // The lease's loopback is its own: nothing answers on the host's.
    assert!(
        TcpStream::connect(("127.0.0.1", LEASE_PORT)).await.is_err(),
        "the lease's port is on the host loopback"
    );

    let GetSandboxDomainResponse::Available { endpoint, .. } =
        resolve_when_listening(&worker, &workspace, &forwards, &lease).await?
    else {
        return Err("expected an endpoint for the lease's port".into());
    };
    let mut client = TcpStream::connect(&endpoint).await?;
    client.write_all(b"hello").await?;
    client.shutdown().await?;
    let mut reply = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), client.read_to_end(&mut reply))
        .await
        .map_err(|_| "the reply never finished")??;
    assert_eq!(reply, b"pong:hello");

    // A port nothing listens on still gets a listener, and the client sees a
    // closed connection rather than a hang.
    let GetSandboxDomainResponse::Available { endpoint: closed, .. } = forwards.resolve(&lease, 18081).await else {
        return Err("expected a forward for an unused port".into());
    };
    let mut refused = TcpStream::connect(&closed).await?;
    let mut nothing = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), refused.read_to_end(&mut nothing))
        .await
        .map_err(|_| "a forward to a closed port left the client hanging")?
        .unwrap_or_default();
    assert!(nothing.is_empty());

    worker.cancel(&lease).await?;
    for _ in 0..50 {
        if !forwards.holds(&lease).await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!forwards.holds(&lease).await, "the lease outlived its cancel");
    assert_eq!(
        forwards.resolve(&lease, LEASE_PORT).await,
        GetSandboxDomainResponse::Denied(LeaseError::LeaseNotFound {
            lease_id: lease.clone()
        })
    );
    // Another socket may own the endpoint's port by now, so a connection alone says nothing. Only the lease's
    // server answers the probe. The unit tests of `port_forward` check that the listener itself closes.
    let probe = tokio::time::timeout(Duration::from_secs(10), probe_answers(&endpoint)).await;
    assert!(!matches!(probe, Ok(Ok(()))), "the forward outlived the lease");
    Ok(())
}

/// The worker binary always reports filesystem violations, which starts each
/// lease behind the observer. The lease then runs in a user namespace nested
/// inside the one that owns its network namespace, and the bridge must still
/// reach the lease's loopback.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_behind_the_filesystem_observer_is_reached_through_the_bridge() -> TestResult {
    if !tools_available()? {
        return Ok(());
    }
    let root = tempfile::TempDir::new()?;
    let workspace = workspace_with_server(root.path())?;
    let backend = BubblewrapBackend::new(which::which("bwrap")?).with_observer(helper_binary());
    let (denials, _reported) = FsDenialSink::channel();
    let spec = LaunchSpec {
        binary: PathBuf::from("/bin/sh"),
        args: vec!["/workspace/server.sh".to_string()],
        env: vec![("PATH".to_string(), "/usr/bin:/bin".to_string())],
        workspace_host_path: workspace.clone(),
        workspace_sandbox_path: PathBuf::from("/workspace"),
        workspace_readonly: false,
        egress_policy: EgressPolicy::DenyAll,
        extra_binds: vec![],
        user: None,
        limits: ResourceLimits::default(),
        fs_policy: None,
        platform: Default::default(),
        fs_denials: Some(denials),
    };
    let launched = backend.launch(&spec).await?;

    let answered = format!("bridge answered {} bytes", b"pong:ready".len());
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    let mut last = String::new();
    while tokio::time::Instant::now() < deadline {
        last = direct_dial(launched.pid, &helper_binary()).await;
        if last == answered {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut tree = String::new();
    process_tree(launched.pid, 0, &mut tree);
    if let Some(mut child) = launched.child.lock().await.take() {
        let _ = child.kill().await;
    }
    assert_eq!(
        last,
        answered,
        "process tree:\n{tree}server.log:\n{}",
        std::fs::read_to_string(workspace.join("server.log")).unwrap_or_default()
    );
    Ok(())
}
