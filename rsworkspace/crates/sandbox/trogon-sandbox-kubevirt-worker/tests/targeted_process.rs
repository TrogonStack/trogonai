//! The real worker and verifier over NATS, backed by the scripted Kubernetes API.
mod fake_cluster;
mod provider_support;
mod support;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use axum::{Router, body::Body, extract::Request};
use fake_cluster::{Effect, FakeCluster, Fault, Verb};
use futures::StreamExt;
use http_body_util::BodyExt;
use provider_support::{lease, registry_request};
use serde_json::json;
use support::{Boxed, TestResult};
use tokio::process::{Child, Command};
use trogon_nats::test_support::CoreTestServer;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderDispatchPayload, ProviderDispatchReply, ProviderKind, WorkerDispatchProtocol,
    WorkerHeartbeat, WorkerId,
};
use trogon_sandbox_protocol::{AUTH_HEADER, DispatchSigner, OP_LEASE_DISPATCH, VerbScope, subjects};

async fn cluster_config(cluster: &FakeCluster, path: &Path) -> TestResult {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let server = format!("http://{}", listener.local_addr()?);
    let cluster = cluster.clone();
    let app = Router::new().fallback(move |req: Request| {
        let cluster = cluster.clone();
        async move {
            let (parts, body) = req.into_parts();
            let bytes = body
                .collect()
                .await
                .map_err(|_| http::StatusCode::BAD_REQUEST)?
                .to_bytes();
            let reply = cluster
                .handle(http::Request::from_parts(parts, bytes.into()))
                .await
                .map_err(|_| http::StatusCode::SERVICE_UNAVAILABLE)?;
            Ok::<_, http::StatusCode>(reply.map(Body::new))
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    std::fs::write(
        path,
        serde_json::to_vec(&json!({
            "apiVersion":"v1","kind":"Config","current-context":"test",
            "clusters":[{"name":"local","cluster":{"server":server}}],
            "contexts":[{"name":"test","context":{"cluster":"local","user":"test"}}],
            "users":[{"name":"test","user":{}}]
        }))?,
    )?;
    Ok(())
}

async fn start(
    client: &async_nats::Client,
    nats: &str,
    state: &Path,
    cluster: &FakeCluster,
    signer: &DispatchSigner,
) -> Boxed<(Child, WorkerHeartbeat)> {
    let mut beats = client
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::KubeVirt))
        .await?;
    trogon_nats::test_support::confirm_subscribed(client).await?;
    let child = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-kubevirt-worker"))
        .env("KUBECONFIG", state.join("kubeconfig"))
        .env("SANDBOX_DISPATCH_VERIFY", "require")
        .env(
            "SANDBOX_DISPATCH_PUBLIC_KEYS",
            format!("{}:{}", signer.key_id(), signer.public_key_b64()),
        )
        .env("SANDBOX_DISPATCH_FENCE_FILE", state.join("fence"))
        .args([
            "--metrics-addr",
            "127.0.0.1:0",
            "--nats-url",
            nats,
            "--k8s-namespace",
            &cluster.namespace(),
            "--worker-id",
            "worker-1",
            "--image",
            "example.invalid/base:1",
            "--state-dir",
        ])
        .arg(state.join("custody"))
        .arg("--dispatch-ledger-file")
        .arg(state.join("dispatch.sqlite"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let beat = tokio::time::timeout(Duration::from_secs(30), beats.next())
        .await?
        .ok_or("no heartbeat")?;
    Ok((child, serde_json::from_slice(&beat.payload)?))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_worker_serves_signed_cleanup_from_its_first_heartbeat_and_retries_after_restart() -> TestResult {
    let nats = CoreTestServer::start().await;
    let url = format!("nats://{}", nats.address());
    let client = async_nats::connect(&url).await?;
    let cluster = FakeCluster::new();
    let files = tempfile::tempdir()?;
    cluster_config(&cluster, &files.path().join("kubeconfig")).await?;
    let signer = DispatchSigner::new("kubevirt-test", [42; 32]);
    let (mut child, beat) = start(&client, &url, files.path(), &cluster, &signer).await?;
    assert_eq!(beat.dispatch_protocol, WorkerDispatchProtocol::TargetedV1);
    let target = DispatchTarget {
        worker_id: WorkerId::new("worker-1")?,
        attempt_id: DispatchAttemptId::new("attempt-a")?,
        epoch: Some(LeaseEpoch::FIRST),
    };
    let dispatch = ProviderDispatchPayload {
        lease_id: lease(),
        request: registry_request()?,
        correlation_id: None,
        resolved_drives: vec![],
        target: Some(target.clone()),
    };
    let signed = signer.sign_payload(&serde_json::to_vec(&dispatch)?, OP_LEASE_DISPATCH)?;
    let reply = client
        .request(
            subjects::worker_dispatch(ProviderKind::KubeVirt, &target.worker_id),
            signed.into(),
        )
        .await?;
    assert!(
        matches!(
            serde_json::from_slice::<ProviderDispatchReply>(&reply.payload)?,
            ProviderDispatchReply::Granted(_)
        ),
        "{:?}",
        reply.payload
    );
    let subject = subjects::worker_cleanup(ProviderKind::KubeVirt, &target.worker_id);
    let request = ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: lease(),
            provider: ProviderKind::KubeVirt,
            target: target.clone(),
        },
        intent: CancelIntent::Release,
    };
    let body = serde_json::to_vec(&request)?;
    let scope = VerbScope {
        tenant: dispatch.request.tenant,
        lease_id: lease(),
        worker_id: Some(target.worker_id),
        attempt_id: Some(target.attempt_id),
        epoch: target.epoch,
    };
    let send = async |scope: &VerbScope| -> Boxed<serde_json::Value> {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(AUTH_HEADER, signer.sign_verb(&subject, &body, scope)?);
        let reply = client
            .request_with_headers(subject.clone(), headers, body.clone().into())
            .await?;
        Ok(serde_json::from_slice(&reply.payload)?)
    };
    let wrong = VerbScope {
        attempt_id: Some(DispatchAttemptId::new("other")?),
        ..scope.clone()
    };
    assert_eq!(send(&wrong).await?["error"], "dispatch_auth");
    assert_eq!(cluster.count_requests(Verb::Delete, "virtualmachines"), 0);
    cluster.inject(Fault::new(Verb::Delete, "virtualmachines", Effect::Reject(500)));
    assert!(matches!(
        serde_json::from_value::<ProviderCleanupResponse>(send(&scope).await?)?,
        ProviderCleanupResponse::Failed { .. }
    ));
    child.kill().await?;
    let (_restarted, beat) = start(&client, &url, files.path(), &cluster, &signer).await?;
    assert_eq!(beat.capacity.current_leases, 1);
    assert_eq!(
        serde_json::from_value::<ProviderCleanupResponse>(send(&scope).await?)?,
        ProviderCleanupResponse::Cleaned {
            identity: request.identity,
            intent: request.intent
        }
    );
    assert!(cluster.names("virtualmachines").is_empty());
    assert!(cluster.names("datavolumes").is_empty());
    Ok(())
}
