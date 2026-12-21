//! Releases wait in the release stream for a builder. A release published while no builder runs is captured once one
//! starts, a release whose builder stopped mid-export is delivered again and does not block the tenant, and a release
//! whose snapshot record could not be written stays in the stream until it can be.
//!
//! The broker announces releases with `NatsBus::publish_with_msg_id`, the same call used here. Starts a NATS server in
//! a container through Docker.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use async_nats::jetstream::{self, consumer};
use bytes::Bytes;
use futures::StreamExt;
use prometheus::Registry as MetricsRegistry;
use tokio_util::sync::CancellationToken;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_broker::bus::BrokerBus;
use trogon_sandbox_broker::lease_release_stream::ensure_lease_release_stream;
use trogon_sandbox_broker::nats_bus::NatsBus;
use trogon_sandbox_broker::snapshot_accounting::SnapshotAccountingStore;
use trogon_sandbox_broker::snapshot_capture_status::{NatsKvSnapshotCaptureStatusStore, SnapshotCaptureStatusStore};
use trogon_sandbox_contract::{
    ArtifactType, Digest, LeaseId, LeaseReleased, LeaseReleasedReason, SnapshotCaptureStatus, SnapshotExportOutcome,
    SnapshotPolicy, SnapshotReceipt, TenantId, WorkerId,
};
use trogon_sandbox_protocol::subjects::{
    LEASE_RELEASE_STREAM, SNAPSHOT_KV_BUCKET, lease_released, worker_snapshot_export,
};
use trogon_sandbox_snapshot_builder::security::{SbomRequirement, UnscoredFindings};
use trogon_sandbox_snapshot_builder::{BuilderConfig, SnapshotBuilder, SnapshotBuilderMetrics};

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

const WORKER: &str = "lost-release-worker";
const TENANT: &str = "tenant-lost-release";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_published_while_no_builder_runs_is_captured_once_one_starts() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let nats = server.client().await;
    let exports = answer_exports(&nats).await?;

    // The broker opened the release stream at startup; no builder runs yet (a deploy, a crash, a restart).
    ensure_lease_release_stream(&jetstream::new(nats.clone())).await?;
    let event = release("lease-released-while-down")?;
    announce(&NatsBus::new(nats.clone()), &event).await?;

    let cancel = CancellationToken::new();
    let builder = tokio::spawn(connect(&server).await?.run(cancel.clone()));
    let status = wait_for_status(&nats, &event.lease_id).await;

    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(10), builder).await;

    let status = status?;
    assert!(
        matches!(status, SnapshotCaptureStatus::Created { .. }),
        "a release published while no builder ran was not captured: {status:?}"
    );
    assert_eq!(exports.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_whose_builder_stopped_mid_export_does_not_block_tenant_deletions() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let nats = server.client().await;
    let js = jetstream::new(nats.clone());
    let exports = answer_exports(&nats).await?;
    let accounting = SnapshotAccountingStore::open(js.clone()).await?;
    let tenant = TenantId::new(TENANT)?;
    let unrelated = Digest::new(format!("sha256:{}", "c".repeat(64)))?;

    drop(connect(&server).await?);
    let releases = shorten_ack_wait(&js, Duration::from_secs(2)).await?;
    let event = release("lease-builder-stopped")?;
    announce(&NatsBus::new(nats.clone()), &event).await?;

    // A builder takes the release and reserves its capture, then stops before the export binds it.
    let taken = releases
        .batch()
        .max_messages(1)
        .expires(Duration::from_secs(5))
        .messages()
        .await?
        .next()
        .await
        .ok_or("the release was not delivered")??;
    let _stopped = accounting
        .reserve(
            &tenant,
            &event.lease_id,
            &format!("release:{}", event.lease_id.as_str()),
        )
        .await
        .map_err(|refusal| format!("reservation refused: {refusal:?}"))?;
    drop(taken);
    assert!(
        matches!(
            accounting.claim_delete(&tenant, &unrelated).await,
            Err(trogon_sandbox_contract::SnapshotAccountingRefusal::Pending)
        ),
        "the stopped builder's reservation blocks deletions"
    );

    let cancel = CancellationToken::new();
    let builder = tokio::spawn(connect(&server).await?.run(cancel.clone()));
    let status = wait_for_status(&nats, &event.lease_id).await;
    let pending = accounting
        .pending_captures(&tenant)
        .await
        .map_err(|refusal| format!("pending captures unreadable: {refusal:?}"));
    let claim = accounting.claim_delete(&tenant, &unrelated).await;

    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(10), builder).await;

    let status = status?;
    assert!(
        matches!(status, SnapshotCaptureStatus::Failed { .. }),
        "expected the interrupted capture to fail, got {status:?}"
    );
    let pending = pending?;
    assert!(
        pending.is_empty(),
        "the stopped builder's capture is still pending: {pending:?}"
    );
    assert!(
        matches!(claim, Ok(None)),
        "a deletion claim is still refused: {claim:?}"
    );
    assert_eq!(
        exports.load(Ordering::SeqCst),
        0,
        "the redelivered release must not repeat the worker export"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_whose_snapshot_record_was_not_written_is_published_once_it_can_be() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let nats = server.client().await;
    let js = jetstream::new(nats.clone());
    let exports = answer_exports(&nats).await?;

    let cancel = CancellationToken::new();
    let builder = tokio::spawn(connect(&server).await?.run(cancel.clone()));
    // The snapshot metadata bucket goes away after the builder opened it, so writing the record fails.
    js.delete_key_value(SNAPSHOT_KV_BUCKET).await?;
    let event = release("lease-record-unwritten")?;
    announce(&NatsBus::new(nats.clone()), &event).await?;
    tokio::time::timeout(Duration::from_secs(30), async {
        while exports.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    js.create_key_value(jetstream::kv::Config {
        bucket: SNAPSHOT_KV_BUCKET.to_string(),
        history: 1,
        ..Default::default()
    })
    .await?;
    let status = wait_for_status(&nats, &event.lease_id).await;

    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(10), builder).await;

    let status = status?;
    assert!(
        matches!(status, SnapshotCaptureStatus::Created { .. }),
        "a release whose record was not written was not published once it could be: {status:?}"
    );
    assert_eq!(
        exports.load(Ordering::SeqCst),
        1,
        "the retry resumes from the bound capture instead of exporting again"
    );
    Ok(())
}

fn release(lease: &str) -> Result<LeaseReleased, Box<dyn std::error::Error + Send + Sync>> {
    Ok(LeaseReleased {
        lease_id: LeaseId::new(lease),
        tenant: TenantId::new(TENANT)?,
        reason: LeaseReleasedReason::Completed,
        snapshot_out: Some(SnapshotPolicy {
            artifact_type: ArtifactType::SandboxRootfsV1,
            target_repository: "snapshots/lost-release/rootfs".to_string(),
            retention: None,
            prewarm: None,
            tag_name: None,
        }),
        worker_id: Some(WorkerId::new(WORKER)?),
        correlation_id: None,
        restored_from: None,
        released_at: Some(SystemTime::now()),
    })
}

/// Publishes a release the way the broker does.
async fn announce(bus: &NatsBus, event: &LeaseReleased) -> TestResult {
    bus.publish_with_msg_id(
        &lease_released(&event.lease_id),
        &format!("lease_released.{}", event.lease_id.as_str()),
        Bytes::from(serde_json::to_vec(event)?),
    )
    .await
    .map_err(|error| format!("announce failed: {error}"))?;
    Ok(())
}

/// A worker that answers every export at once. Returns how many exports it was asked for.
async fn answer_exports(
    nats: &async_nats::Client,
) -> Result<Arc<AtomicUsize>, Box<dyn std::error::Error + Send + Sync>> {
    let mut requests = nats.subscribe(worker_snapshot_export(&WorkerId::new(WORKER)?)).await?;
    trogon_nats::test_support::confirm_subscribed(nats).await?;
    let count = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&count);
    let worker_nats = nats.clone();
    let outcome = Bytes::from(serde_json::to_vec(&SnapshotExportOutcome::Ok(SnapshotReceipt {
        digest: Digest::new(format!("sha256:{}", "a".repeat(64)))?,
        bytes: 1,
        artifact_type: ArtifactType::SandboxRootfsV1,
    }))?);
    tokio::spawn(async move {
        while let Some(message) = requests.next().await {
            counted.fetch_add(1, Ordering::SeqCst);
            if let Some(reply) = message.reply {
                let _ = worker_nats.publish(reply, outcome.clone()).await;
            }
        }
    });
    Ok(count)
}

async fn connect(server: &JetStreamTestServer) -> Result<SnapshotBuilder, Box<dyn std::error::Error + Send + Sync>> {
    let config = BuilderConfig {
        nats_url: format!("nats://{}", server.address()),
        nats_creds_file: None,
        default_registry: "127.0.0.1:1".to_string(),
        max_concurrent: NonZeroUsize::MIN,
        cosign_kms_uri: None,
        scan_cvss_threshold: 7.0,
        require_scan_pass: false,
        unscored_findings: UnscoredFindings::Refuse,
        sbom: SbomRequirement::Required,
        oci_insecure_registries: Vec::new(),
        dispatch_signer: None,
    };
    let metrics = SnapshotBuilderMetrics::register(&MetricsRegistry::new())?;
    Ok(SnapshotBuilder::connect(config, metrics).await?)
}

/// Shortens the builders' ack wait so a redelivery comes within the test.
async fn shorten_ack_wait(
    js: &jetstream::Context,
    ack_wait: Duration,
) -> Result<consumer::PullConsumer, Box<dyn std::error::Error + Send + Sync>> {
    let stream = js.get_stream(LEASE_RELEASE_STREAM).await?;
    let name = stream
        .consumer_names()
        .next()
        .await
        .ok_or("the release stream has no consumer")??;
    Ok(stream
        .update_consumer(consumer::pull::Config {
            durable_name: Some(name),
            ack_policy: consumer::AckPolicy::Explicit,
            ack_wait,
            max_ack_pending: 256,
            max_deliver: -1,
            ..Default::default()
        })
        .await?)
}

async fn wait_for_status(
    nats: &async_nats::Client,
    lease: &LeaseId,
) -> Result<SnapshotCaptureStatus, Box<dyn std::error::Error + Send + Sync>> {
    let statuses = NatsKvSnapshotCaptureStatusStore::new(jetstream::new(nats.clone())).await?;
    Ok(tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(Some(status)) = statuses.get(lease).await {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?)
}
