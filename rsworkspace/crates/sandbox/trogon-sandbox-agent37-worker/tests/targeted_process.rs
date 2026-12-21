//! The real worker binary over NATS, backed by the fake Agent37 API.
mod support;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use futures::StreamExt;
use support::*;
use tokio::process::{Child, Command};
use trogon_nats::test_support::CoreTestServer;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseId, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderDispatchPayload, ProviderDispatchReply, ProviderKind, WorkerAuthorityRequest,
    WorkerDispatchProtocol, WorkerHeartbeat,
};
use trogon_sandbox_protocol::{
    AUTH_HEADER, DispatchSigner, ENV_FENCE_FILE, ENV_PUBLIC_KEYS, ENV_PUBLIC_KEYS_FILE, ENV_VERIFY_MODE,
    OP_LEASE_DISPATCH, VerbScope, subjects,
};

/// A worker binary with its NATS server, its fake API and the first heartbeat it sent.
struct Running {
    beat: WorkerHeartbeat,
    client: async_nats::Client,
    fake: Agent37,
    child: Child,
    command: Command,
    _nats: CoreTestServer,
    _state: tempfile::TempDir,
}

fn worker(nats: &str, fake: &Agent37, state: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-agent37-worker"));
    command
        .env_remove("TROGON_SANDBOX_WORKER_ID")
        .env_remove("SANDBOX_WORKER_AUTHORITY")
        .env_remove(ENV_VERIFY_MODE)
        .env_remove(ENV_PUBLIC_KEYS)
        .env_remove(ENV_PUBLIC_KEYS_FILE)
        .env("AGENT37_API_KEY", KEY)
        .env("TROGON_SANDBOX_NATS_URL", nats)
        .env("TROGON_SANDBOX_AGENT37_API_URL", fake.url())
        .env("TROGON_SANDBOX_AGENT37_TEMPLATE", TEMPLATE)
        .env("TROGON_SANDBOX_AGENT37_STATE_DIR", state.join("worker"))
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
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::Agent37))
        .await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
    let fake = Agent37::start().await;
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
        let subject = subjects::worker_dispatch(ProviderKind::Agent37, &target.worker_id);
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
    let signer = DispatchSigner::new("agent37-test", [42; 32]);
    let running = start(Some(&signer)).await?;
    assert_eq!(running.beat.dispatch_protocol, WorkerDispatchProtocol::TargetedV1);
    let (dispatch, target) = running.granted(&signer).await?;

    let cleanup = ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::Agent37,
            target: target.clone(),
        },
        intent: CancelIntent::Release,
    };
    let body = serde_json::to_vec(&cleanup)?;
    let subject = subjects::worker_cleanup(ProviderKind::Agent37, &target.worker_id);
    running.client.request(subject.clone(), body.clone().into()).await?;
    assert_eq!(running.fake.instances().len(), 1);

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
    assert!(running.fake.instances().is_empty());
    Ok(())
}

/// A restart destroys every instance the worker owned, and its first authority check tells the broker so.
#[tokio::test]
async fn a_restart_reports_the_lease_it_lost_on_its_authority_check() -> TestResult {
    let signer = DispatchSigner::new("agent37-test", [42; 32]);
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
        provider: ProviderKind::Agent37,
        target,
    };
    assert_eq!(check.lost, vec![lost]);
    assert!(running.fake.instances().is_empty());
    Ok(())
}
