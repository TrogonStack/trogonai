//! The worker binary with a dispatch ledger and required dispatch signatures: it announces targeted dispatch, answers
//! a signed dispatch once per attempt, refuses a cleanup signed for another assignment, and confirms a cleanup only
//! once the sandbox is deleted, so a failed delete is retried. Like a legacy cancel, a cleanup ends the lease's
//! terminals. Without required signatures it stays on legacy dispatch, since it could not authorize a cleanup.

#![cfg(unix)]

mod gateway_support;
mod support;

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use futures::StreamExt;
use gateway_support::{GatewayServer, request_until_answered};
use serde_json::{Value, json};
use support::{Boxed, Fake, SANDBOX, TestResult, key, request_json, sandbox_route};
use tokio::process::{Child, Command};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{
    DispatchAttemptId, LeaseEpoch, LeaseId, ProviderKind, TenantId, TerminalDimension, TerminalId, TerminalOp,
    TerminalOutput, TerminalRequest, TerminalResponse, WorkerDispatchProtocol, WorkerHeartbeat, WorkerId,
};
use trogon_sandbox_protocol::subjects::{provider_terminal, terminal_output};
use trogon_sandbox_protocol::{
    AUTH_HEADER, DispatchSigner, OP_LEASE_DISPATCH, VerbScope, subjects, terminal_output_bytes,
};
use trogon_std::env::{ReadEnv, SystemEnv};

const BINARY: &str = env!("CARGO_BIN_EXE_trogon-sandbox-daytona-worker");
const LEASE: &str = "lease-signed";
const ATTEMPT: &str = "attempt-a";
/// The tenant `request_json` leases for, which the dispatch fence binds the lease to.
const TENANT: &str = "t";
const WAIT: Duration = Duration::from_secs(60);

struct Worker {
    client: async_nats::Client,
    signer: DispatchSigner,
    worker_id: WorkerId,
    _child: Child,
    _ledger: tempfile::TempDir,
}

impl Worker {
    fn target(&self, attempt: &str) -> Value {
        json!({"worker_id": self.worker_id.as_str(), "attempt_id": attempt, "epoch": 1})
    }

    fn scope(&self, attempt: &str) -> Result<VerbScope, Boxed> {
        Ok(VerbScope {
            tenant: TenantId::new(TENANT)?,
            lease_id: LeaseId::new(LEASE),
            worker_id: Some(self.worker_id.clone()),
            attempt_id: Some(DispatchAttemptId::new(attempt)?),
            epoch: Some(LeaseEpoch::new(1)?),
        })
    }

    /// Sends a signed dispatch once, without retrying: a worker that heartbeats must already serve its dispatch subject.
    async fn dispatch(&self) -> Result<Value, Boxed> {
        let body = json!({"lease_id": LEASE, "request": request_json(), "target": self.target(ATTEMPT)});
        let signed = self
            .signer
            .sign_payload(&serde_json::to_vec(&body)?, OP_LEASE_DISPATCH)?;
        let subject = subjects::worker_dispatch(ProviderKind::Daytona, &self.worker_id);
        let reply = tokio::time::timeout(WAIT, self.client.request(subject, signed.into())).await??;
        Ok(serde_json::from_slice(&reply.payload)?)
    }

    /// Sends a cleanup for `attempt`, signed for the attempt `signed_for`.
    async fn cleanup(&self, attempt: &str, signed_for: &str) -> Result<Value, Boxed> {
        let subject = subjects::worker_cleanup(ProviderKind::Daytona, &self.worker_id);
        let body = serde_json::to_vec(&json!({
            "identity": {"lease_id": LEASE, "provider": "daytona", "target": self.target(attempt)},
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

/// The worker binary against `fake`, keeping its dispatch ledger at `ledger`.
fn worker_command(nats: &JetStreamTestServer, fake: &Fake, ledger: &std::path::Path) -> Command {
    let mut command = Command::new(BINARY);
    command
        .env_clear()
        .env("PATH", SystemEnv.var("PATH").unwrap_or_default())
        .env("DAYTONA_API_KEY", key())
        .env("RUST_LOG", "off")
        .env("SANDBOX_NATS_URL", format!("nats://{}", nats.address()))
        .env("DAYTONA_BASE_URL", &fake.url)
        .env("SANDBOX_DAYTONA_GUEST_ARCHITECTURE", "arm64")
        .env("SANDBOX_DAYTONA_DISPATCH_LEDGER_FILE", ledger)
        .args(["--metrics-addr", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

/// The first heartbeat on `client`'s `beats`.
async fn first_heartbeat(beats: &mut async_nats::Subscriber) -> Result<WorkerHeartbeat, Boxed> {
    let beat = tokio::time::timeout(WAIT, beats.next()).await?.ok_or("no heartbeat")?;
    Ok(serde_json::from_slice(&beat.payload)?)
}

/// Starts the worker binary against `fake` with a dispatch ledger and required signatures, and waits for its first
/// heartbeat.
async fn start(nats: &JetStreamTestServer, fake: &Fake) -> Result<Worker, Boxed> {
    let client = nats.client().await;
    let ledger = tempfile::tempdir()?;
    let signer = DispatchSigner::new("daytona-process", [7; 32]);
    let mut beats = client
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::Daytona))
        .await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
    let child = worker_command(nats, fake, &ledger.path().join("ledger.sqlite3"))
        .env("SANDBOX_DISPATCH_VERIFY", "require")
        .env(
            "SANDBOX_DISPATCH_PUBLIC_KEYS",
            format!("{}:{}", signer.key_id(), signer.public_key_b64()),
        )
        .spawn()?;
    let beat = first_heartbeat(&mut beats).await?;
    assert_eq!(beat.dispatch_protocol, WorkerDispatchProtocol::TargetedV1);
    assert!(beat.supports_lease_epoch.is_supported());
    Ok(Worker {
        client,
        signer,
        worker_id: beat.worker_id,
        _child: child,
        _ledger: ledger,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_targeted_lease_is_dispatched_once_and_cleaned_up_only_when_exactly_signed() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let fake = Fake::with_sandbox().await?;
    let worker = start(&nats, &fake).await?;

    let granted = worker.dispatch().await?;
    let again = worker.dispatch().await?;
    assert_eq!(granted, again);
    assert_eq!(granted["attempt_id"], ATTEMPT, "{granted}");
    let creates = fake.calls("POST", "/sandboxes");
    assert_eq!(creates.len(), 1);
    assert_eq!(creates[0].json()["cpu_arch"], "arm64");

    // The dispatch fence refuses a request signed for an attempt that is not the live one before the cleanup handler
    // sees it; the handler's own exact-scope check stands behind it.
    let foreign = worker.cleanup(ATTEMPT, "attempt-other").await?;
    assert_eq!(foreign["error"], "dispatch_auth", "{foreign}");
    assert_eq!(
        fake.count("DELETE", &sandbox_route()),
        0,
        "a cleanup signed for another attempt deletes nothing"
    );

    fake.json("DELETE", &sandbox_route(), 500, json!({"message": "boom"}));
    let failed = worker.cleanup(ATTEMPT, ATTEMPT).await?;
    assert_eq!(failed["outcome"], "failed", "{failed}");
    assert_eq!(fake.count("DELETE", &sandbox_route()), 1, "{failed}");

    fake.json("DELETE", &sandbox_route(), 200, json!({}));
    let cleaned = worker.cleanup(ATTEMPT, ATTEMPT).await?;
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    assert_eq!(fake.count("DELETE", &sandbox_route()), 2);
    Ok(())
}

fn open_terminal(id: &str) -> Result<Vec<u8>, Boxed> {
    Ok(serde_json::to_vec(&TerminalRequest {
        lease_id: LeaseId::new(LEASE),
        terminal_id: TerminalId::new(id)?,
        op: TerminalOp::Open {
            cols: TerminalDimension::new(80)?,
            rows: TerminalDimension::new(24)?,
            cmd: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            resume_from: None,
        },
    })?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_targeted_cleanup_ends_the_lease_terminals() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let fake = Fake::with_sandbox().await?;
    let gateway = GatewayServer::start().await?;
    gateway.accept_token(&format!("{SANDBOX}#tok-1"));
    fake.json(
        "GET",
        &sandbox_route(),
        200,
        json!({
            "id": SANDBOX, "status": "running", "region_id": "us",
            "toolbox_proxy_url": format!("{}/box", fake.url),
            "ssh_gateway_host": "127.0.0.1", "ssh_gateway_port": gateway.addr.port(),
        }),
    );
    fake.script(
        "POST",
        &format!("{}/access-token", sandbox_route()),
        vec![
            support::Reply::json(201, support::toolbox_token()),
            support::Reply::json(
                201,
                json!({
                    "access_token": "tok-1", "token_type": "Bearer", "operations": ["ssh"], "ports": [],
                    "expires_at": "2099-01-01T00:00:00Z",
                }),
            ),
        ],
    );
    let worker = start(&nats, &fake).await?;
    worker.dispatch().await?;
    let id = TerminalId::new("term-1")?;
    let mut output = worker.client.subscribe(terminal_output(&id)).await?;
    let subject = provider_terminal(ProviderKind::Daytona, &LeaseId::new(LEASE));
    let reply = request_until_answered(&worker.client, &subject, open_terminal("term-1")?).await?;
    let opened: TerminalResponse = serde_json::from_slice(&reply.payload)?;
    assert_eq!(opened, TerminalResponse::Opened { terminal_id: id });
    let mut seen = String::new();
    while !seen.contains("ready") {
        let message = output.next().await.ok_or("the output ended")?;
        let frame: TerminalOutput = serde_json::from_slice(&message.payload)?;
        let bytes = terminal_output_bytes(&frame).ok_or("the terminal ended early")?;
        seen.push_str(&String::from_utf8_lossy(&bytes));
    }

    fake.json("DELETE", &sandbox_route(), 200, json!({}));
    let cleaned = worker.cleanup(ATTEMPT, ATTEMPT).await?;
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");

    let ended = async {
        loop {
            let message = output.next().await.ok_or("the output ended without an exit frame")?;
            if matches!(serde_json::from_slice(&message.payload)?, TerminalOutput::Exit { .. }) {
                return Ok::<_, Boxed>(());
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), ended).await??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ledger_without_required_signatures_stays_on_legacy_dispatch() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let client = nats.client().await;
    let fake = Fake::with_sandbox().await?;
    let ledger = tempfile::tempdir()?;
    let mut beats = client
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::Daytona))
        .await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
    let _child = worker_command(&nats, &fake, &ledger.path().join("ledger.sqlite3")).spawn()?;

    let beat = first_heartbeat(&mut beats).await?;

    assert_eq!(beat.dispatch_protocol, WorkerDispatchProtocol::Legacy);
    Ok(())
}
