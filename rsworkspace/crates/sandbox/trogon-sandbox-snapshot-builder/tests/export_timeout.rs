//! A worker export that outlives the builder's request timeout has an unknown outcome. The builder records the
//! capture as failed and abandons the accounting reservation it took for it, because a pending capture refuses every
//! deletion claim for the tenant.
//!
//! Starts a NATS server in a container through Docker.

use std::num::NonZeroUsize;
use std::time::{Duration, SystemTime};

use async_nats::{Request, RequestErrorKind, jetstream};
use bytes::Bytes;
use futures::StreamExt;
use prometheus::Registry as MetricsRegistry;
use tokio_util::sync::CancellationToken;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_broker::snapshot_accounting::SnapshotAccountingStore;
use trogon_sandbox_broker::snapshot_capture_status::{NatsKvSnapshotCaptureStatusStore, SnapshotCaptureStatusStore};
use trogon_sandbox_contract::{
    ArtifactType, Digest, LeaseId, LeaseReleased, LeaseReleasedReason, SnapshotCaptureStatus, SnapshotExportOutcome,
    SnapshotPolicy, SnapshotReceipt, TenantId, WorkerId,
};
use trogon_sandbox_protocol::subjects::{lease_released, worker_snapshot_export};
use trogon_sandbox_snapshot_builder::security::{SbomRequirement, UnscoredFindings};
use trogon_sandbox_snapshot_builder::{BuilderConfig, SnapshotBuilder, SnapshotBuilderMetrics};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const WORKER: &str = "export-timeout-worker";
const TENANT: &str = "tenant-export-timeout";
/// Longer than async-nats' default request timeout (10s), which the builder's export request uses.
const WORKER_EXPORT_TIME: Duration = Duration::from_secs(12);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_timed_out_export_does_not_block_tenant_deletions() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let nats = server.client().await;
    let js = jetstream::new(nats.clone());
    let accounting = SnapshotAccountingStore::open(js.clone()).await?;
    let tenant = TenantId::new(TENANT)?;
    let unrelated = Digest::new(format!("sha256:{}", "c".repeat(64)))?;

    assert!(
        accounting.claim_delete(&tenant, &unrelated).await.is_ok(),
        "before the release, a deletion claim is not refused"
    );

    // A worker whose export finishes, and replies, after the builder stopped waiting.
    let mut exports = nats.subscribe(worker_snapshot_export(&WorkerId::new(WORKER)?)).await?;
    let late_reply = serde_json::to_vec(&SnapshotExportOutcome::Ok(SnapshotReceipt {
        digest: Digest::new(format!("sha256:{}", "d".repeat(64)))?,
        bytes: 1,
        artifact_type: ArtifactType::SandboxRootfsV1,
    }))?;
    let (replied, reply_sent) = tokio::sync::oneshot::channel();
    let worker_nats = nats.clone();
    let worker = tokio::spawn(async move {
        let Some(message) = exports.next().await else { return };
        tokio::time::sleep(WORKER_EXPORT_TIME).await;
        if let Some(reply) = message.reply {
            let _ = worker_nats.publish(reply, late_reply.into()).await;
            let _ = worker_nats.flush().await;
        }
        let _ = replied.send(());
    });
    nats.flush().await?;

    let config = BuilderConfig {
        nats_url: format!("nats://{}", server.address()),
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
    let cancel = CancellationToken::new();
    let builder = tokio::spawn(SnapshotBuilder::connect(config, metrics).await?.run(cancel.clone()));

    let lease_id = LeaseId::new("lease-export-timeout");
    let event = LeaseReleased {
        lease_id: lease_id.clone(),
        tenant: tenant.clone(),
        reason: LeaseReleasedReason::Completed,
        snapshot_out: Some(SnapshotPolicy {
            artifact_type: ArtifactType::SandboxRootfsV1,
            target_repository: "snapshots/export-timeout/rootfs".to_string(),
            retention: None,
            prewarm: None,
            tag_name: None,
        }),
        worker_id: Some(WorkerId::new(WORKER)?),
        correlation_id: None,
        restored_from: None,
        released_at: Some(SystemTime::now()),
    };
    wait_for_release_subscription(&nats, &lease_released(&lease_id)).await?;
    nats.publish(lease_released(&lease_id), serde_json::to_vec(&event)?.into())
        .await?;

    // The builder gives up after its request timeout and records the capture as failed.
    let statuses = NatsKvSnapshotCaptureStatusStore::new(js).await?;
    let status = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(Some(status)) = statuses.get(&lease_id).await {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    assert!(
        matches!(status, SnapshotCaptureStatus::Failed { .. }),
        "expected a failed capture, got {status:?}"
    );

    // The worker's late reply lands after the builder gave up; nothing is waiting for it any more.
    tokio::time::timeout(Duration::from_secs(10), reply_sent).await??;

    let pending = accounting
        .pending_captures(&tenant)
        .await
        .map_err(|refusal| format!("pending captures unreadable: {refusal:?}"))?;
    let claim = accounting.claim_delete(&tenant, &unrelated).await;

    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), builder).await;
    worker.abort();

    assert!(pending.is_empty(), "the failed capture is still pending: {pending:?}");
    assert!(
        matches!(claim, Ok(None)),
        "a deletion claim after the failed capture is refused: {claim:?}"
    );
    Ok(())
}

/// Waits until a builder listens on `subject`, which a probe that nobody answers can tell from no listener at all.
async fn wait_for_release_subscription(nats: &async_nats::Client, subject: &str) -> TestResult {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let request = Request::new()
                .payload(Bytes::from_static(b"{}"))
                .timeout(Some(Duration::from_millis(50)));
            match nats.send_request(subject.to_string(), request).await {
                Err(error) if error.kind() == RequestErrorKind::TimedOut => return Ok(()),
                Err(error) if error.kind() == RequestErrorKind::NoResponders => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                other => return Err(format!("unexpected release subscription probe result: {other:?}")),
            }
        }
    })
    .await?
    .map_err(Into::into)
}
