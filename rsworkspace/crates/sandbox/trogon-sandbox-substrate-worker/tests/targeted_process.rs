//! The worker binary with a dispatch ledger. With required dispatch signatures it announces targeted dispatch and
//! answers a cleanup signed for exactly its assignment; without them it stays on legacy dispatch. Either way the ledger
//! keeps its worker id across restarts, which is what lets recovery adopt the actors a previous run held.
//!
//! The control plane has no services, so these runs hold no actors; the provider tests cover leasing and cleanup
//! against a fake control plane.

#![cfg(unix)]

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use tonic::service::Routes;
use tonic::transport::Server;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{
    DispatchAttemptId, LeaseEpoch, LeaseId, ProviderKind, TenantId, WorkerDispatchProtocol, WorkerHeartbeat, WorkerId,
};
use trogon_sandbox_protocol::{AUTH_HEADER, DispatchSigner, VerbScope, subjects};
use trogon_std::env::{ReadEnv, SystemEnv};

type Boxed<T> = Result<T, Box<dyn std::error::Error>>;
type TestResult = Boxed<()>;

const WAIT: Duration = Duration::from_secs(60);
const LEASE: &str = "lease-signed";
const ATTEMPT: &str = "attempt-a";

/// A control plane with no services: every call is refused.
fn control_plane() -> Boxed<(String, tokio::task::JoinHandle<()>)> {
    let address = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let task = tokio::spawn(async move {
        let _ = Server::builder().add_routes(Routes::default()).serve(address).await;
    });
    Ok((format!("http://{address}"), task))
}

fn worker_command(
    nats: &JetStreamTestServer,
    control: &str,
    ledger: &Path,
    signer: Option<&DispatchSigner>,
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-substrate-worker"));
    command
        .env_clear()
        .env("PATH", SystemEnv.var("PATH").unwrap_or_default())
        .env("RUST_LOG", "off")
        .env("SANDBOX_SUBSTRATE_DISPATCH_LEDGER_FILE", ledger)
        .args([
            "--nats-url",
            nats.address(),
            "--ate-api-endpoint",
            control,
            "--allow-insecure-router",
            "--agent-image",
            "registry.example/agent@sha256:0000000000000000000000000000000000000000000000000000000000000000",
            "--metrics-addr",
            "127.0.0.1:0",
        ])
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
async fn first_heartbeat(nats: &JetStreamTestServer, mut command: Command) -> Boxed<(Child, WorkerHeartbeat)> {
    let client = nats.client().await;
    let mut beats = client
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::Substrate))
        .await?;
    client.flush().await?;
    let child = command.spawn()?;
    let beat = tokio::time::timeout(WAIT, beats.next()).await?.ok_or("no heartbeat")?;
    Ok((child, serde_json::from_slice(&beat.payload)?))
}

fn signer() -> DispatchSigner {
    DispatchSigner::new("substrate-process", [7; 32])
}

/// A release cleanup of `LEASE`'s attempt `attempt` on `worker`, signed for the attempt `signed_for`.
async fn signed_cleanup(
    client: &async_nats::Client,
    signer: &DispatchSigner,
    worker: &WorkerId,
    attempt: &str,
    signed_for: &str,
) -> Boxed<Value> {
    let subject = subjects::worker_cleanup(ProviderKind::Substrate, worker);
    let target = |attempt: &str| json!({"worker_id": worker.as_str(), "attempt_id": attempt, "epoch": 1});
    let body = serde_json::to_vec(&json!({
        "identity": {"lease_id": LEASE, "provider": "substrate", "target": target(attempt)},
        "intent": "release",
    }))?;
    let scope = VerbScope {
        tenant: TenantId::new("tenant-a")?,
        lease_id: LeaseId::new(LEASE),
        worker_id: Some(worker.clone()),
        attempt_id: Some(DispatchAttemptId::new(signed_for)?),
        epoch: Some(LeaseEpoch::new(1)?),
    };
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(AUTH_HEADER, signer.sign_verb(&subject, &body, &scope)?);
    let reply = tokio::time::timeout(WAIT, client.request_with_headers(subject, headers, body.into())).await??;
    Ok(serde_json::from_slice(&reply.payload)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_required_signatures_the_worker_announces_targeted_dispatch_and_answers_an_exact_cleanup() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let (control, control_task) = control_plane()?;
    let ledger = tempfile::tempdir()?;
    let signer = signer();

    let (_child, beat) = first_heartbeat(
        &nats,
        worker_command(&nats, &control, &ledger.path().join("ledger.sqlite3"), Some(&signer)),
    )
    .await?;
    assert_eq!(beat.dispatch_protocol, WorkerDispatchProtocol::TargetedV1);

    // An attempt this worker never dispatched holds nothing, so its exactly signed cleanup is confirmed at once.
    let client = nats.client().await;
    let cleaned = signed_cleanup(&client, &signer, &beat.worker_id, ATTEMPT, ATTEMPT).await?;
    control_task.abort();

    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cleanup_signed_for_another_attempt_is_refused() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let (control, control_task) = control_plane()?;
    let ledger = tempfile::tempdir()?;
    let signer = signer();
    let (_child, beat) = first_heartbeat(
        &nats,
        worker_command(&nats, &control, &ledger.path().join("ledger.sqlite3"), Some(&signer)),
    )
    .await?;

    let client = nats.client().await;
    let refused = signed_cleanup(&client, &signer, &beat.worker_id, ATTEMPT, "attempt-other").await?;
    control_task.abort();

    assert_ne!(refused["outcome"], "cleaned", "{refused}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_required_signatures_a_ledger_stays_on_legacy_dispatch() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let (control, control_task) = control_plane()?;
    let ledger = tempfile::tempdir()?;

    let (_child, beat) = first_heartbeat(
        &nats,
        worker_command(&nats, &control, &ledger.path().join("ledger.sqlite3"), None),
    )
    .await?;
    control_task.abort();

    assert_eq!(beat.dispatch_protocol, WorkerDispatchProtocol::Legacy);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_worker_keeps_the_id_its_ledger_names() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let (control, control_task) = control_plane()?;
    let ledger = tempfile::tempdir()?;
    let file = ledger.path().join("ledger.sqlite3");

    let (mut first, before) = first_heartbeat(&nats, worker_command(&nats, &control, &file, None)).await?;
    first.kill().await?;
    let (_second, after) = first_heartbeat(&nats, worker_command(&nats, &control, &file, None)).await?;
    control_task.abort();

    assert_eq!(before.worker_id, after.worker_id);
    Ok(())
}
