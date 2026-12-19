//! The real worker binary over NATS, backed by the fake InstaBox API.
mod support;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use futures::StreamExt;
use support::*;
use tokio::process::{Child, Command};
use trogon_nats::test_support::CoreTestServer;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseError, LeaseId,
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderDispatchReply, ProviderKind,
    WorkerAuthorityRequest, WorkerDispatchProtocol, WorkerHeartbeat, WriteFilesRequest, WriteFilesResponse,
};
use trogon_sandbox_protocol::{
    AUTH_HEADER, DispatchSigner, ENV_FENCE_FILE, ENV_PUBLIC_KEYS, ENV_PUBLIC_KEYS_FILE, ENV_VERIFY_MODE,
    OP_LEASE_DISPATCH, VerbScope, subjects,
};

/// A worker binary with its NATS server, its fake API and the first heartbeat it sent.
struct Running {
    beat: WorkerHeartbeat,
    client: async_nats::Client,
    fake: Instabox,
    child: Child,
    command: Command,
    _nats: CoreTestServer,
    _state: tempfile::TempDir,
}

fn worker(nats: &str, fake: &Instabox, state: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-instabox-worker"));
    command
        .env_remove("TROGON_SANDBOX_WORKER_ID")
        .env_remove("SANDBOX_WORKER_AUTHORITY")
        .env_remove(ENV_VERIFY_MODE)
        .env_remove(ENV_PUBLIC_KEYS)
        .env_remove(ENV_PUBLIC_KEYS_FILE)
        .env("INSTABOX_API_KEY", KEY)
        .env("TROGON_SANDBOX_NATS_URL", nats)
        .env("TROGON_SANDBOX_INSTABOX_API_URL", fake.url())
        .env("TROGON_SANDBOX_INSTABOX_TEMPLATE", TEMPLATE)
        .env("TROGON_SANDBOX_INSTABOX_STATE_DIR", state.join("worker"))
        .env("SANDBOX_METRICS_ADDR", "127.0.0.1:0")
        .env(ENV_FENCE_FILE, state.join("fence"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    command
}

/// Starts the binary, requiring signatures from `signer` when there is one, and waits for its first heartbeat.
async fn start(signer: Option<&DispatchSigner>) -> Boxed<Running> {
    let nats = CoreTestServer::start().await;
    let url = format!("nats://{}", nats.address());
    let client = async_nats::connect(&url).await?;
    let mut beats = client
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::Instabox))
        .await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
    let fake = Instabox::start().await;
    let state = tempfile::tempdir()?;
    let mut command = worker(&url, &fake, state.path());
    if let Some(signer) = signer {
        command.env(ENV_VERIFY_MODE, "require").env(
            ENV_PUBLIC_KEYS,
            format!("{}:{}", signer.key_id(), signer.public_key_b64()),
        );
    }
    let child = command.spawn()?;
    let beat = tokio::time::timeout(Duration::from_secs(30), beats.next())
        .await?
        .ok_or("no heartbeat")?;
    Ok(Running {
        beat: serde_json::from_slice(&beat.payload)?,
        client,
        fake,
        child,
        command,
        _nats: nats,
        _state: state,
    })
}

impl Running {
    /// Dispatches a lease signed by `signer`, which the worker grants.
    async fn granted(&self, signer: &DispatchSigner) -> Boxed<(ProviderDispatchPayload, DispatchTarget)> {
        let target = DispatchTarget {
            worker_id: self.beat.worker_id.clone(),
            attempt_id: DispatchAttemptId::new("attempt-1")?,
            epoch: Some(LeaseEpoch::FIRST),
        };
        let dispatch = ProviderDispatchPayload {
            lease_id: LeaseId::new("lease-1"),
            request: request()?,
            correlation_id: None,
            resolved_drives: Vec::new(),
            target: Some(target.clone()),
        };
        let signed = signer.sign_payload(&serde_json::to_vec(&dispatch)?, OP_LEASE_DISPATCH)?;
        let subject = subjects::worker_dispatch(ProviderKind::Instabox, &target.worker_id);
        let reply = self.client.request(subject, signed.into()).await?;
        let reply: ProviderDispatchReply = serde_json::from_slice(&reply.payload)?;
        assert!(matches!(reply, ProviderDispatchReply::Granted(_)), "{reply:?}");
        Ok((dispatch, target))
    }
}

#[tokio::test]
async fn a_worker_that_does_not_require_signatures_announces_legacy_dispatch() -> TestResult {
    let running = start(None).await?;
    assert_eq!(running.beat.dispatch_protocol, WorkerDispatchProtocol::Legacy);
    Ok(())
}

#[tokio::test]
async fn a_worker_that_requires_signatures_announces_targeted_dispatch_and_runs_only_signed_cleanups() -> TestResult {
    let signer = DispatchSigner::new("instabox-test", [42; 32]);
    let running = start(Some(&signer)).await?;
    assert_eq!(running.beat.dispatch_protocol, WorkerDispatchProtocol::TargetedV1);
    let (dispatch, target) = running.granted(&signer).await?;

    let cleanup = ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::Instabox,
            target: target.clone(),
        },
        intent: CancelIntent::Release,
    };
    let body = serde_json::to_vec(&cleanup)?;
    let subject = subjects::worker_cleanup(ProviderKind::Instabox, &target.worker_id);
    running.client.request(subject.clone(), body.clone().into()).await?;
    assert_eq!(running.fake.machines().len(), 1);

    let scope = VerbScope {
        tenant: dispatch.request.tenant,
        lease_id: dispatch.lease_id,
        worker_id: Some(target.worker_id),
        attempt_id: Some(target.attempt_id),
        epoch: target.epoch,
    };
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(AUTH_HEADER, signer.sign_verb(&subject, &body, &scope)?);
    let reply = running
        .client
        .request_with_headers(subject, headers, body.into())
        .await?;
    assert_eq!(
        serde_json::from_slice::<ProviderCleanupResponse>(&reply.payload)?,
        ProviderCleanupResponse::Cleaned {
            identity: cleanup.identity,
            intent: cleanup.intent,
        }
    );
    assert!(running.fake.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn file_transfer_disconnection_is_a_backend_denial() -> TestResult {
    let signer = DispatchSigner::new("instabox-test", [42; 32]);
    let running = start(Some(&signer)).await?;
    let (dispatch, target) = running.granted(&signer).await?;
    let subject = subjects::provider_write_files(ProviderKind::Instabox, &dispatch.lease_id);
    let contents = serde_json::to_vec(&WriteFilesRequest {
        lease_id: dispatch.lease_id.clone(),
        files: Vec::new(),
        as_user: None,
    })?;
    let scope = VerbScope {
        tenant: dispatch.request.tenant,
        lease_id: dispatch.lease_id,
        worker_id: Some(target.worker_id),
        attempt_id: Some(target.attempt_id),
        epoch: target.epoch,
    };
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Sandbox-Transfer", "chunks-v1");
    headers.insert(AUTH_HEADER, signer.sign_verb(&subject, &contents, &scope)?);

    let malformed = running
        .client
        .request_with_headers(subject.clone(), headers.clone(), bytes::Bytes::from_static(b"{}"))
        .await?;
    let malformed: WriteFilesResponse = serde_json::from_slice(&malformed.payload)?;
    assert!(matches!(
        malformed,
        WriteFilesResponse::Denied(LeaseError::InvalidSpec { .. })
    ));

    let inbox = running.client.new_inbox();
    let mut sender = running.client.subscribe(inbox.clone()).await?;
    sender.unsubscribe().await?;
    running.client.flush().await?;
    let body = serde_json::to_vec(&serde_json::json!({"inbox": inbox, "length": contents.len(), "chunk_size": 16}))?;
    headers.insert(AUTH_HEADER, signer.sign_verb(&subject, &contents, &scope)?);
    let disconnected = running
        .client
        .request_with_headers(subject, headers, body.into())
        .await?;
    let disconnected: WriteFilesResponse = serde_json::from_slice(&disconnected.payload)?;
    assert!(matches!(
        disconnected,
        WriteFilesResponse::Denied(LeaseError::Backend { .. })
    ));
    assert_eq!(running.fake.count("PUT", "/files"), 0);
    Ok(())
}

/// A restart destroys every machine the worker owned, and its first authority check tells the broker so.
#[tokio::test]
async fn a_restart_reports_the_lease_it_lost_on_its_authority_check() -> TestResult {
    let signer = DispatchSigner::new("instabox-test", [42; 32]);
    let mut running = start(Some(&signer)).await?;
    let (dispatch, target) = running.granted(&signer).await?;
    running.child.kill().await?;
    let mut checks = running
        .client
        .subscribe(subjects::worker_authority_check(&target.worker_id))
        .await?;
    trogon_nats::test_support::confirm_subscribed(&running.client).await?;

    running.child = running.command.spawn()?;

    let check = tokio::time::timeout(Duration::from_secs(30), checks.next())
        .await?
        .ok_or("no authority check")?;
    let check: WorkerAuthorityRequest = serde_json::from_slice(&check.payload)?;
    let lost = LeaseAttemptIdentity {
        lease_id: dispatch.lease_id,
        provider: ProviderKind::Instabox,
        target,
    };
    assert_eq!(check.lost, vec![lost]);
    assert!(running.fake.machines().is_empty());
    Ok(())
}
