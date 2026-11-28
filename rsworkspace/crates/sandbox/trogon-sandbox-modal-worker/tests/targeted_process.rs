//! The worker binary with a dispatch ledger. With required dispatch signatures it announces targeted dispatch,
//! answers a signed dispatch once per attempt, refuses a cleanup signed for another assignment, and confirms a cleanup
//! only once the sandbox is terminated, so a failed terminate is retried. After a restart it keeps its id, counts the
//! sandbox it still holds, and still ends it. Without required signatures it stays on legacy dispatch.

#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use support::*;
use tokio::process::{Child, Command};
use trogon_sandbox_contract::{
    DispatchAttemptId, LeaseEpoch, LeaseId, ProviderKind, TenantId, WorkerDispatchProtocol, WorkerHeartbeat, WorkerId,
};
use trogon_sandbox_protocol::{AUTH_HEADER, DispatchSigner, OP_LEASE_DISPATCH, VerbScope, subjects};
use trogon_std::env::{ReadEnv, SystemEnv};

const BINARY: &str = env!("CARGO_BIN_EXE_trogon-sandbox-modal-worker");
const FAKE_PYTHON: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake_python.sh");
const LEASE: &str = "lease-signed";
const ATTEMPT: &str = "attempt-a";
/// The tenant `request_json` leases for, which the dispatch fence binds the lease to.
const TENANT: &str = "test";
const WAIT: Duration = Duration::from_secs(60);

/// Files a worker keeps across restarts, and the fake bridge's switches.
struct Files {
    _directory: tempfile::TempDir,
    ledger: PathBuf,
    fence: PathBuf,
    calls: PathBuf,
    fail_terminate: PathBuf,
}

impl Files {
    fn new() -> Boxed<Self> {
        let directory = tempfile::tempdir()?;
        let path = |name: &str| directory.path().join(name);
        Ok(Self {
            ledger: path("ledger.sqlite3"),
            fence: path("fence.json"),
            calls: path("calls"),
            fail_terminate: path("fail-terminate"),
            _directory: directory,
        })
    }

    /// How many times the bridge ran `op`.
    fn calls(&self, op: &str) -> Boxed<usize> {
        Ok(match std::fs::read_to_string(&self.calls) {
            Ok(calls) => calls.lines().filter(|line| *line == op).count(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error.into()),
        })
    }
}

fn worker_command(nats: &Nats, files: &Files, signer: Option<&DispatchSigner>) -> Command {
    let mut command = Command::new(BINARY);
    command
        .env_clear()
        .env("PATH", SystemEnv.var("PATH").unwrap_or_default())
        .env("RUST_LOG", "off")
        .env("TROGON_SANDBOX_NATS_URL", nats.url())
        .env("TROGON_SANDBOX_MODAL_PYTHON", FAKE_PYTHON)
        .env("TROGON_SANDBOX_MODAL_DISPATCH_LEDGER_FILE", &files.ledger)
        .env("TROGON_SANDBOX_DISPATCH_FENCE_FILE", &files.fence)
        .env("TROGON_FAKE_CALLS", &files.calls)
        .env("TROGON_FAKE_FAIL_TERMINATE_ONCE", &files.fail_terminate)
        .args(["--metrics-addr", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(signer) = signer {
        command.env("SANDBOX_DISPATCH_VERIFY", "require").env(
            "SANDBOX_DISPATCH_PUBLIC_KEYS",
            format!("{}:{}", signer.key_id(), signer.public_key_b64()),
        );
    }
    command
}

/// Spawns `command` and waits for the first heartbeat it publishes.
async fn first_heartbeat(nats: &Nats, mut command: Command) -> Boxed<(Child, WorkerHeartbeat)> {
    let client = nats.client().await?;
    let mut beats = client
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::Modal))
        .await?;
    client.flush().await?;
    let child = command.spawn()?;
    let beat = tokio::time::timeout(WAIT, beats.next()).await?.ok_or("no heartbeat")?;
    Ok((child, serde_json::from_slice(&beat.payload)?))
}

struct Worker {
    client: async_nats::Client,
    signer: DispatchSigner,
    worker_id: WorkerId,
}

impl Worker {
    fn target(&self, attempt: &str) -> Value {
        json!({"worker_id": self.worker_id.as_str(), "attempt_id": attempt, "epoch": 1})
    }

    fn scope(&self, attempt: &str) -> Boxed<VerbScope> {
        Ok(VerbScope {
            tenant: TenantId::new(TENANT)?,
            lease_id: LeaseId::new(LEASE),
            worker_id: Some(self.worker_id.clone()),
            attempt_id: Some(DispatchAttemptId::new(attempt)?),
            epoch: Some(LeaseEpoch::new(1)?),
        })
    }

    /// Sends a signed dispatch once, without retrying: a worker that heartbeats must already serve its dispatch subject.
    async fn dispatch(&self) -> Boxed<Value> {
        let body = json!({"lease_id": LEASE, "request": request_json(), "target": self.target(ATTEMPT)});
        let signed = self
            .signer
            .sign_payload(&serde_json::to_vec(&body)?, OP_LEASE_DISPATCH)?;
        let subject = subjects::worker_dispatch(ProviderKind::Modal, &self.worker_id);
        let reply = tokio::time::timeout(WAIT, self.client.request(subject, signed.into())).await??;
        Ok(serde_json::from_slice(&reply.payload)?)
    }

    /// Sends a cleanup for `attempt`, signed for the attempt `signed_for`.
    async fn cleanup(&self, attempt: &str, signed_for: &str) -> Boxed<Value> {
        let subject = subjects::worker_cleanup(ProviderKind::Modal, &self.worker_id);
        let body = serde_json::to_vec(&json!({
            "identity": {"lease_id": LEASE, "provider": "modal", "target": self.target(attempt)},
            "intent": "release",
        }))?;
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(
            AUTH_HEADER,
            self.signer.sign_verb(&subject, &body, &self.scope(signed_for)?)?,
        );
        let reply =
            tokio::time::timeout(WAIT, self.client.request_with_headers(subject, headers, body.into())).await??;
        Ok(serde_json::from_slice(&reply.payload)?)
    }
}

fn signer() -> DispatchSigner {
    DispatchSigner::new("modal-process", [7; 32])
}

async fn signed_worker(nats: &Nats, files: &Files) -> Boxed<(Child, Worker, WorkerHeartbeat)> {
    let signer = signer();
    let (child, beat) = first_heartbeat(nats, worker_command(nats, files, Some(&signer))).await?;
    assert_eq!(beat.dispatch_protocol, WorkerDispatchProtocol::TargetedV1);
    let worker = Worker {
        client: nats.client().await?,
        signer,
        worker_id: beat.worker_id.clone(),
    };
    Ok((child, worker, beat))
}

fn touch(path: &Path) -> TestResult {
    std::fs::write(path, b"")?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_targeted_lease_is_dispatched_once_and_cleaned_up_only_when_exactly_signed() -> TestResult {
    let nats = Nats::start().await;
    let files = Files::new()?;
    let (_child, worker, _) = signed_worker(&nats, &files).await?;

    let granted = worker.dispatch().await?;
    let again = worker.dispatch().await?;
    assert_eq!(granted, again);
    assert_eq!(granted["attempt_id"], ATTEMPT, "{granted}");
    assert_eq!(files.calls("create")?, 1);

    // The dispatch fence refuses a request signed for an attempt that is not the live one before the cleanup handler
    // sees it; the handler's own exact-scope check stands behind it.
    let foreign = worker.cleanup(ATTEMPT, "attempt-other").await?;
    assert_eq!(foreign["error"], "dispatch_auth", "{foreign}");
    assert_eq!(
        files.calls("terminate")?,
        0,
        "a cleanup signed for another attempt ends nothing"
    );

    touch(&files.fail_terminate)?;
    let failed = worker.cleanup(ATTEMPT, ATTEMPT).await?;
    assert_eq!(failed["outcome"], "failed", "{failed}");
    assert_eq!(files.calls("terminate")?, 1);

    let cleaned = worker.cleanup(ATTEMPT, ATTEMPT).await?;
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    assert_eq!(files.calls("terminate")?, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_worker_keeps_its_id_counts_the_held_sandbox_and_still_ends_it() -> TestResult {
    let nats = Nats::start().await;
    let files = Files::new()?;
    let (mut first, worker, before) = signed_worker(&nats, &files).await?;
    worker.dispatch().await?;
    first.kill().await?;

    let (_second, worker, after) = signed_worker(&nats, &files).await?;

    assert_eq!(before.worker_id, after.worker_id);
    assert_eq!(
        after.capacity.current_leases, 1,
        "the restart lost the lease, but its sandbox still takes a slot"
    );
    let cleaned = worker.cleanup(ATTEMPT, ATTEMPT).await?;
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    assert_eq!(files.calls("terminate")?, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ledger_without_required_signatures_stays_on_legacy_dispatch() -> TestResult {
    let nats = Nats::start().await;
    let files = Files::new()?;

    let (_child, beat) = first_heartbeat(&nats, worker_command(&nats, &files, None)).await?;

    assert_eq!(beat.dispatch_protocol, WorkerDispatchProtocol::Legacy);
    Ok(())
}
