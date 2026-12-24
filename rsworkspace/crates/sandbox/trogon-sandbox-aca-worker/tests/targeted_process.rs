//! The worker binary with a dispatch ledger. With required dispatch signatures it announces targeted dispatch,
//! answers a signed dispatch once per attempt, refuses a cleanup signed for another assignment, and confirms a cleanup
//! only once the session is deleted, so a failed delete is retried. Without them it stays on legacy dispatch. Either
//! way the ledger keeps its worker id across restarts.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, UNIX_EPOCH};

use futures::StreamExt;
use serde_json::{Value, json};
use support::lease::Lease;
use tokio::process::{Child, Command};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{
    CredentialIssueOutcome, CredentialIssueResponse, CredentialProvider, DispatchAttemptId, LeaseEpoch, LeaseId,
    ProviderKind, ShortLivedToken, TenantId, TokenId, WorkerDispatchProtocol, WorkerHeartbeat, WorkerId,
};
use trogon_sandbox_protocol::subjects::{self, credential_issue};
use trogon_sandbox_protocol::{AUTH_HEADER, DispatchSigner, OP_LEASE_DISPATCH, VerbScope};
use trogon_std::env::{ReadEnv, SystemEnv};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

type Boxed = Box<dyn std::error::Error + Send + Sync>;
type TestResult = Result<(), Boxed>;

const BINARY: &str = env!("CARGO_BIN_EXE_trogon-sandbox-aca-worker");
const KIND: ProviderKind = ProviderKind::AzureContainerApps;
const LEASE: &str = "lease-signed";
const ATTEMPT: &str = "attempt-a";
const TENANT: &str = "acme";
const SESSION: &str = "/management/session";
const WAIT: Duration = Duration::from_secs(60);

/// Azure for the binary: the login authority and the session pool's data plane, on one server. Session deletes answer
/// with `deletes` in turn, then succeed.
async fn azure(deletes: &[u16]) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path_regex(r"/oauth2/v2\.0/token$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"access_token": "exchanged"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(SESSION))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"properties": {"status": "Ready"}})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/management/code/execute"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"properties": {"exitCode": 0}})))
        .mount(&server)
        .await;
    for status in deletes {
        Mock::given(method("DELETE"))
            .and(path(SESSION))
            .respond_with(ResponseTemplate::new(*status))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("DELETE"))
        .and(path(SESSION))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    server
}

async fn deletes(azure: &MockServer) -> Result<usize, Boxed> {
    let received = azure.received_requests().await.ok_or("request recording is off")?;
    Ok(received
        .iter()
        .filter(|request| request.method == wiremock::http::Method::DELETE)
        .count())
}

/// Stands in for the credential broker: every Azure credential asked for `TENANT` is a service principal.
async fn credential_broker(client: &async_nats::Client) -> Result<(), Boxed> {
    let mut requests = client
        .subscribe(credential_issue(CredentialProvider::Azure, &TenantId::new(TENANT)?))
        .await?;
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(request) = requests.next().await {
            let Some(reply) = request.reply else { continue };
            let issued = CredentialIssueOutcome::Ok(CredentialIssueResponse {
                token_id: TokenId::new("tok-1"),
                token: ShortLivedToken::new("client:secret:tenant"),
                expires_at: UNIX_EPOCH + Duration::from_secs(4_000_000_000),
            });
            if let Ok(body) = serde_json::to_vec(&issued) {
                let _ = responder.publish(reply, body.into()).await;
            }
        }
    });
    client.flush().await?;
    Ok(())
}

/// The worker binary against `azure`, keeping its dispatch ledger at `ledger`.
fn worker_command(nats: &JetStreamTestServer, azure: &MockServer, ledger: &Path) -> Command {
    let mut command = Command::new(BINARY);
    command
        .env_clear()
        .env("PATH", SystemEnv.var("PATH").unwrap_or_default())
        .env("RUST_LOG", "off")
        .env("SANDBOX_ACA_DISPATCH_LEDGER_FILE", ledger)
        .args([
            "--nats-url",
            nats.address(),
            "--pool-management-endpoint",
            &format!("{}/management", azure.uri()),
            "--login-endpoint",
            &azure.uri(),
            "--session-pool-name",
            "pool",
            "--metrics-addr",
            "127.0.0.1:0",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

/// Spawns `command` and waits for the first heartbeat it publishes.
async fn first_heartbeat(nats: &JetStreamTestServer, command: &mut Command) -> Result<(Child, WorkerHeartbeat), Boxed> {
    let client = nats.client().await;
    let mut beats = client.subscribe(subjects::worker_heartbeat_filter(KIND)).await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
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
        let request = Lease::empty().tenant(TENANT).json();
        let body = json!({"lease_id": LEASE, "request": request, "target": self.target(ATTEMPT)});
        let signed = self
            .signer
            .sign_payload(&serde_json::to_vec(&body)?, OP_LEASE_DISPATCH)?;
        let subject = subjects::worker_dispatch(KIND, &self.worker_id);
        let reply = tokio::time::timeout(WAIT, self.client.request(subject, signed.into())).await??;
        Ok(serde_json::from_slice(&reply.payload)?)
    }

    /// Sends a cleanup for `attempt`, signed for the attempt `signed_for`.
    async fn cleanup(&self, attempt: &str, signed_for: &str) -> Result<Value, Boxed> {
        let subject = subjects::worker_cleanup(KIND, &self.worker_id);
        let body = serde_json::to_vec(&json!({
            "identity": {"lease_id": LEASE, "provider": "azure_container_apps", "target": self.target(attempt)},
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_targeted_lease_is_dispatched_once_and_cleaned_up_only_when_exactly_signed() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let client = nats.client().await;
    credential_broker(&client).await?;
    let azure = azure(&[500]).await;
    let ledger = tempfile::tempdir()?;
    let signer = DispatchSigner::new("aca-process", [7; 32]);
    let (_child, beat) = first_heartbeat(
        &nats,
        worker_command(&nats, &azure, &ledger.path().join("ledger.sqlite3"))
            .env("SANDBOX_DISPATCH_VERIFY", "require")
            .env(
                "SANDBOX_DISPATCH_PUBLIC_KEYS",
                format!("{}:{}", signer.key_id(), signer.public_key_b64()),
            ),
    )
    .await?;
    assert_eq!(beat.dispatch_protocol, WorkerDispatchProtocol::TargetedV1);
    assert!(beat.supports_lease_epoch.is_supported());
    let worker = Worker {
        client,
        signer,
        worker_id: beat.worker_id,
    };

    let granted = worker.dispatch().await?;
    let again = worker.dispatch().await?;
    assert_eq!(granted, again);
    assert_eq!(granted["attempt_id"], ATTEMPT, "{granted}");

    // The dispatch fence refuses a request signed for an attempt that is not the live one before the cleanup handler
    // sees it; the handler's own exact-scope check stands behind it.
    let foreign = worker.cleanup(ATTEMPT, "attempt-other").await?;
    assert_eq!(foreign["error"], "dispatch_auth", "{foreign}");
    assert_eq!(
        deletes(&azure).await?,
        0,
        "a cleanup signed for another attempt deletes nothing"
    );

    let failed = worker.cleanup(ATTEMPT, ATTEMPT).await?;
    assert_eq!(failed["outcome"], "failed", "{failed}");
    assert_eq!(deletes(&azure).await?, 1);

    let cleaned = worker.cleanup(ATTEMPT, ATTEMPT).await?;
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    assert_eq!(deletes(&azure).await?, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ledger_without_required_signatures_stays_on_legacy_dispatch() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let azure = azure(&[]).await;
    let ledger = tempfile::tempdir()?;

    let (_child, beat) = first_heartbeat(
        &nats,
        &mut worker_command(&nats, &azure, &ledger.path().join("ledger.sqlite3")),
    )
    .await?;

    assert_eq!(beat.dispatch_protocol, WorkerDispatchProtocol::Legacy);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_worker_keeps_the_id_its_ledger_names() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let azure = azure(&[]).await;
    let ledger = tempfile::tempdir()?;
    let file = ledger.path().join("ledger.sqlite3");

    let (mut first, before) = first_heartbeat(&nats, &mut worker_command(&nats, &azure, &file)).await?;
    first.kill().await?;
    let (_second, after) = first_heartbeat(&nats, &mut worker_command(&nats, &azure, &file)).await?;

    assert_eq!(before.worker_id, after.worker_id);
    Ok(())
}
