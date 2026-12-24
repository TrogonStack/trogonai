use std::sync::Arc;

use async_nats::jetstream::{self, consumer};
use futures::StreamExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use trogon_sandbox_broker::snapshot_accounting::SnapshotAccountingStore;
use trogon_sandbox_broker::snapshot_capture_status::{NatsKvSnapshotCaptureStatusStore, SnapshotCaptureStatusStore};
use trogon_sandbox_broker::snapshot_tag::{JetStreamSnapshotTagAuditor, NatsKvSnapshotTagStore, SnapshotTagStore};
use trogon_sandbox_contract::LeaseReleased;
use trogon_sandbox_oci::artifact_type_label;
use trogon_sandbox_protocol::nats_connect;
use trogon_sandbox_protocol::subjects::LEASE_RELEASE_STREAM;

use crate::constants::{
    RELEASE_FETCH_EXPIRES, RELEASE_FETCH_RETRY_DELAY, RELEASE_MAX_DELIVERIES, TAG_AUDIT_JETSTREAM_REPLICAS,
};
use crate::release_delivery::ReleaseDelivery;
use crate::release_outcome::{ReleaseOutcome, capture_status};
use crate::release_processor::ReleaseProcessor;
use crate::release_stream::open_release_consumer;
use crate::{BuilderConfig, ExportError, SnapshotBuilderError, SnapshotBuilderMetrics, SnapshotKvStore, TagRecovery};

/// Takes lease releases from the release stream and publishes, secures, and tags the snapshot each one asks for.
pub struct SnapshotBuilder {
    processor: Arc<ReleaseProcessor>,
    releases: consumer::PullConsumer,
    tag_store: Arc<dyn SnapshotTagStore>,
    capture_status_store: Arc<dyn SnapshotCaptureStatusStore>,
    tag_recovery: Arc<TagRecovery>,
    metrics: SnapshotBuilderMetrics,
}

impl SnapshotBuilder {
    pub async fn connect(config: BuilderConfig, metrics: SnapshotBuilderMetrics) -> Result<Self, SnapshotBuilderError> {
        let nats = nats_connect::connect_persistent(&config.nats_url, config.nats_creds_file.as_deref())
            .await
            .map_err(|source| SnapshotBuilderError::Connect {
                url: nats_connect::redact_server_userinfo(&config.nats_url),
                source,
            })?;
        let js = jetstream::new(nats.clone());
        let kv = SnapshotKvStore::open(js.clone()).await?;
        let audit = Arc::new(JetStreamSnapshotTagAuditor::new(js.clone(), TAG_AUDIT_JETSTREAM_REPLICAS).await?);
        let tag_store: Arc<dyn SnapshotTagStore> = Arc::new(NatsKvSnapshotTagStore::new(js.clone(), audit).await?);
        let accounting = SnapshotAccountingStore::open(js.clone()).await?;
        let tag_recovery = Arc::new(TagRecovery::open(js.clone(), nats.clone()).await?);
        let capture_status_store: Arc<dyn SnapshotCaptureStatusStore> =
            Arc::new(NatsKvSnapshotCaptureStatusStore::new(js.clone()).await?);
        let releases = open_release_consumer(&js).await?;
        Ok(Self {
            releases,
            processor: Arc::new(ReleaseProcessor {
                nats,
                kv,
                tag_store: Arc::clone(&tag_store),
                accounting,
                config,
            }),
            tag_store,
            capture_status_store,
            tag_recovery,
            metrics,
        })
    }

    /// The NATS connection the builder serves on.
    pub fn nats(&self) -> &async_nats::Client {
        &self.processor.nats
    }

    pub fn metrics(&self) -> SnapshotBuilderMetrics {
        self.metrics.clone()
    }

    pub async fn run(self, cancel: CancellationToken) -> Result<(), SnapshotBuilderError> {
        let config = &self.processor.config;
        let semaphore = Arc::new(Semaphore::new(config.max_concurrent.get()));
        // From the consumer's own ack wait: an existing consumer keeps the one it was created with.
        let heartbeat_every = self.releases.cached_info().config.ack_wait / 3;
        let recovery_cancel = cancel.child_token();
        let mut recovery =
            tokio::spawn(Arc::clone(&self.tag_recovery).run(Arc::clone(&self.tag_store), recovery_cancel.clone()));
        let mut recovery_result = None;

        info!(
            stream = LEASE_RELEASE_STREAM,
            max_concurrent = config.max_concurrent.get(),
            default_registry = %config.default_registry,
            "snapshot builder ready"
        );

        // A release is fetched only once a slot is free to work on it, so no release waits unacknowledged in a
        // buffer while its ack wait runs out.
        let releases = &self.releases;
        loop {
            let next = async {
                let permit = Arc::clone(&semaphore).acquire_owned().await.ok()?;
                Some((permit, next_release(releases).await))
            };
            let (permit, message) = tokio::select! {
                result = &mut recovery => {
                    recovery_result = Some(result);
                    break;
                }
                _ = cancel.cancelled() => break,
                next = next => match next {
                    Some(next) => next,
                    None => break,
                },
            };
            let Some(message) = message else { continue };
            let delivery = ReleaseDelivery::start(message, heartbeat_every);
            self.metrics
                .queue_depth
                .set(i64::try_from(delivery.pending).unwrap_or(i64::MAX));
            let event: LeaseReleased = match serde_json::from_slice(delivery.payload()) {
                Ok(event) => event,
                Err(error) => {
                    warn!(%error, "discarding malformed LeaseReleased payload");
                    self.metrics.failed_total.with_label_values(&["invalid_payload"]).inc();
                    delivery.finish().await;
                    continue;
                }
            };
            if event.snapshot_out.is_none() {
                delivery.finish().await;
                continue;
            }
            tokio::spawn(handle_release(
                Arc::clone(&self.processor),
                Arc::clone(&self.capture_status_store),
                self.metrics.clone(),
                event,
                delivery,
                permit,
            ));
        }
        info!("snapshot builder shutting down");

        recovery_cancel.cancel();
        match recovery_result {
            Some(result) => result??,
            None => recovery.await??,
        }
        Ok(())
    }
}

/// Takes the next release from the stream, or `None` when none arrived within one fetch.
async fn next_release(releases: &consumer::PullConsumer) -> Option<jetstream::Message> {
    let fetched = async {
        let mut batch = releases
            .batch()
            .max_messages(1)
            .expires(RELEASE_FETCH_EXPIRES)
            .messages()
            .await?;
        batch.next().await.transpose()
    }
    .await;
    match fetched {
        Ok(message) => message,
        Err(error) => {
            warn!(%error, "failed to fetch a lease release; retrying");
            tokio::time::sleep(RELEASE_FETCH_RETRY_DELAY).await;
            None
        }
    }
}

async fn handle_release(
    processor: Arc<ReleaseProcessor>,
    capture_status_store: Arc<dyn SnapshotCaptureStatusStore>,
    metrics: SnapshotBuilderMetrics,
    event: LeaseReleased,
    delivery: ReleaseDelivery,
    permit: OwnedSemaphorePermit,
) {
    metrics.inflight.inc();
    let result = match event.snapshot_out.as_ref() {
        Some(policy) => {
            processor
                .process(&event, policy, delivery.stored_at, delivery.redelivered())
                .await
        }
        None => Err(ExportError::Permanent(
            "snapshot_out missing on release event".to_string(),
        )),
    };
    metrics.inflight.dec();

    let result = match result {
        Err(ExportError::Deferred(reason)) if delivery.exhausted() => Err(ExportError::Permanent(format!(
            "still unsettled after {RELEASE_MAX_DELIVERIES} deliveries: {reason}"
        ))),
        other => other,
    };
    if matches!(result, Err(ExportError::Deferred(_) | ExportError::AbandonDeferred(_))) {
        delivery.retry_later().await;
    } else {
        let status = capture_status(&result);
        if let Err(error) = capture_status_store.record(&event.lease_id, status).await {
            warn!(lease_id = %event.lease_id.as_str(), %error, "failed to record snapshot capture status");
        }
        delivery.finish().await;
    }
    drop(permit);
    report(&metrics, &event, result);
}

fn report(metrics: &SnapshotBuilderMetrics, event: &LeaseReleased, result: Result<ReleaseOutcome, ExportError>) {
    match result {
        Ok(outcome) => {
            if let Some(error) = outcome.post_publish_failure {
                warn!(lease_id = %event.lease_id.as_str(), %error, "snapshot published but a later step failed");
                metrics.failed_total.with_label_values(&[error.reason_label()]).inc();
            }
            metrics
                .pushed_total
                .with_label_values(&[artifact_type_label(outcome.receipt.artifact_type)])
                .inc();
        }
        Err(error) => {
            warn!(lease_id = %event.lease_id.as_str(), %error, "snapshot export failed");
            metrics.failed_total.with_label_values(&[error.reason_label()]).inc();
        }
    }
}
