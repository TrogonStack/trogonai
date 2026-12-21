use std::sync::Arc;
use std::time::SystemTime;

use async_nats::Client;
use tracing::{Instrument, info};
use trogon_sandbox_broker::snapshot_accounting::{CaptureReservation, SnapshotAccountingStore};
use trogon_sandbox_broker::snapshot_tag::SnapshotTagStore;
use trogon_sandbox_contract::{
    LeaseReleased, OciArtifactRef, SnapshotAccountingDisposition, SnapshotAccountingRefusal, SnapshotKvRecord,
    SnapshotPolicy, SnapshotPublished, SnapshotPublishedTag, SnapshotReceipt,
};

use crate::accounting_confirmation::confirm_accounting;
use crate::accounting_retry::while_unavailable;
use crate::auto_tag::auto_tag_with_retry;
use crate::constants::{
    ACCOUNTING_RETRY_BACKOFF, SPAN_SNAPSHOT_EXPORT, SPAN_SNAPSHOT_KV_WRITE, SPAN_SNAPSHOT_PUBLISHED,
    SPAN_SNAPSHOT_SECURITY_PIPELINE, TAG_RETRY_BACKOFF,
};
use crate::export::export_with_retry;
use crate::release_outcome::ReleaseOutcome;
use crate::release_tag::ReleaseTag;
use crate::security::{SecurityConfig, SecurityError, run_security_pipeline};
use crate::{BuilderConfig, ExportError, SnapshotKvStore};

/// Carries one released lease from its worker export to a moved tag.
pub(crate) struct ReleaseProcessor {
    pub(crate) nats: Client,
    pub(crate) kv: SnapshotKvStore,
    pub(crate) tag_store: Arc<dyn SnapshotTagStore>,
    pub(crate) accounting: Arc<SnapshotAccountingStore>,
    pub(crate) config: BuilderConfig,
}

impl ReleaseProcessor {
    pub(crate) async fn process(
        &self,
        event: &LeaseReleased,
        policy: &SnapshotPolicy,
        observed_at: SystemTime,
        redelivered: bool,
    ) -> Result<ReleaseOutcome, ExportError> {
        let lease_id = event.lease_id.as_str();
        let correlation_id = event.correlation_id.as_ref().map_or("unknown", |id| id.as_str());
        let default_registry = self.config.default_registry.as_str();
        let capture_key = format!("release:{lease_id}");
        let reservation = match self
            .accounting
            .reserve(&event.tenant, &event.lease_id, &capture_key)
            .await
        {
            Ok(reservation) => reservation,
            // An earlier delivery of this release reserved the capture, and the builder holding it sent no progress
            // for a whole ack wait. Only that builder could bind the reservation, so it is abandoned instead of
            // refusing every deletion claim for the tenant. The worker export is not repeated. When the abandon fails,
            // the release stays in the stream so the next delivery tries again. With no capture under the key, the
            // refusal came from the tenant's pending deletion, which refuses a first delivery the same way.
            Err(SnapshotAccountingRefusal::Pending) if redelivered => {
                let abandoned = self
                    .accounting
                    .abandon_pending(&event.tenant, &event.lease_id, &capture_key)
                    .await;
                return Err(match abandoned {
                    Ok(()) => ExportError::Interrupted,
                    Err(SnapshotAccountingRefusal::UnknownGeneration) => {
                        ExportError::Permanent("snapshot reservation refused: Pending".to_string())
                    }
                    Err(reason) => ExportError::AbandonDeferred(format!("{reason:?}")),
                });
            }
            Err(reason) => return Err(accounting_failure("snapshot reservation refused", reason)),
        };

        let receipt = match self.export_and_bind(event, policy, &reservation, correlation_id).await {
            Ok(receipt) => receipt,
            Err(error) => {
                // Only this call binds the reservation, and it has stopped trying. Left pending, the reservation
                // would refuse every deletion claim for the tenant. An export the worker finishes later is an
                // artifact with no catalog record, which the orphan pass removes. Abandoning refuses a reservation
                // that is already bound, so a bind whose reply was lost is never undone. When the abandon fails, the
                // release stays in the stream and its next delivery abandons the reservation.
                return Err(match self.accounting.abandon_unexported(&reservation).await {
                    Ok(()) => error,
                    Err(reason) => ExportError::AbandonDeferred(format!("{reason:?} after {error}")),
                });
            }
        };

        let env_digest = if self.config.require_scan_pass || self.config.cosign_kms_uri.is_some() {
            let security_config = SecurityConfig {
                registry: default_registry.to_string(),
                insecure_registries: self.config.oci_insecure_registries.clone(),
                cosign_kms_uri: self.config.cosign_kms_uri.clone(),
                scan_cvss_threshold: self.config.scan_cvss_threshold,
                require_scan_pass: self.config.require_scan_pass,
                unscored_findings: self.config.unscored_findings,
                sbom: self.config.sbom,
                preparation: Default::default(),
            };
            let span = tracing::info_span!(
                SPAN_SNAPSHOT_SECURITY_PIPELINE,
                lease_id,
                digest = %receipt.digest,
                correlation_id,
            );
            run_security_pipeline(&security_config, policy, &receipt)
                .instrument(span)
                .await
                .map_err(security_error_to_export)?
        } else {
            None
        };

        let record = SnapshotKvRecord {
            lease_id: event.lease_id.clone(),
            tenant: event.tenant.clone(),
            digest: receipt.digest.clone(),
            artifact_type: receipt.artifact_type,
            registry: default_registry.to_string(),
            repository: policy.target_repository.clone(),
            parent: event.restored_from.clone(),
            created_at: Some(reservation.created_at),
            env_digest,
        };
        {
            let span = tracing::info_span!(SPAN_SNAPSHOT_KV_WRITE, lease_id, digest = %receipt.digest, correlation_id);
            self.kv.put(&record).instrument(span).await.map_err(|error| {
                settle_or_defer(
                    error.is_transient(),
                    format!("failed to write snapshot KV record: {error}"),
                )
            })?;
        }

        let published = SnapshotPublished {
            lease_id: event.lease_id.clone(),
            digest: receipt.digest.clone(),
            artifact_type: receipt.artifact_type,
            tenant: event.tenant.clone(),
            bytes: receipt.bytes,
            generation: Some(reservation.generation.clone()),
            correlation_id: event.correlation_id.clone(),
            // Listeners and the tag store must use the same release ordering.
            tag: policy.tag_name.clone().map(|name| SnapshotPublishedTag {
                name,
                set_at: event.released_at.unwrap_or(observed_at),
                retention: policy.retention,
            }),
        };
        self.accounting
            .stage_publication(&published)
            .await
            .map_err(|reason| accounting_failure("snapshot seal refused", reason))?;
        {
            let span = tracing::info_span!(SPAN_SNAPSHOT_PUBLISHED, lease_id, digest = %receipt.digest, correlation_id);
            self.accounting
                .enqueue(&published)
                .instrument(span)
                .await
                .map_err(|reason| accounting_failure("failed to persist SnapshotPublished", reason))?;
        }

        let post_publish_failure = self
            .confirm_and_tag(event, policy, &receipt, &published, observed_at)
            .await;

        info!(lease_id, digest = %receipt.digest, correlation_id, "snapshot published");
        Ok(ReleaseOutcome {
            receipt,
            post_publish_failure,
        })
    }

    /// Exports the release's snapshot, unless the reservation is already bound to one, and binds the reservation to it.
    async fn export_and_bind(
        &self,
        event: &LeaseReleased,
        policy: &SnapshotPolicy,
        reservation: &CaptureReservation,
        correlation_id: &str,
    ) -> Result<SnapshotReceipt, ExportError> {
        let default_registry = self.config.default_registry.as_str();
        let receipt = async {
            match while_unavailable("snapshot binding lookup", ACCOUNTING_RETRY_BACKOFF, || {
                self.accounting.binding(reservation)
            })
            .await
            .map_err(|reason| ExportError::Permanent(format!("snapshot binding unavailable: {reason:?}")))?
            {
                Some(binding) => Ok(SnapshotReceipt {
                    digest: binding.reference.digest,
                    bytes: binding.bytes,
                    artifact_type: binding.reference.artifact_type,
                }),
                None => {
                    export_with_retry(
                        &self.nats,
                        self.config.dispatch_signer.as_deref(),
                        event,
                        default_registry,
                    )
                    .await
                }
            }
        }
        .instrument(tracing::info_span!(
            SPAN_SNAPSHOT_EXPORT,
            lease_id = event.lease_id.as_str(),
            correlation_id
        ))
        .await?;

        // The receipt is only in memory until the bind lands, so an unavailable store is waited out here rather than
        // left to a later delivery, which could not resume. Binding the same receipt again is accepted.
        let reference = OciArtifactRef {
            registry: default_registry.to_string(),
            repository: policy.target_repository.clone(),
            digest: receipt.digest.clone(),
            artifact_type: receipt.artifact_type,
        };
        while_unavailable("snapshot bind", ACCOUNTING_RETRY_BACKOFF, || {
            self.accounting.bind(reservation, reference.clone(), &receipt)
        })
        .await
        .map_err(|reason| ExportError::Permanent(format!("snapshot binding refused: {reason:?}")))?;
        Ok(receipt)
    }

    async fn confirm_and_tag(
        &self,
        event: &LeaseReleased,
        policy: &SnapshotPolicy,
        receipt: &SnapshotReceipt,
        published: &SnapshotPublished,
        observed_at: SystemTime,
    ) -> Option<ExportError> {
        match confirm_accounting(&self.nats, published).await {
            // Unconfirmed accounting is always reported, but only a release that asked for a tag has one held back.
            Err(reason) if policy.tag_name.is_some() => Some(ExportError::TagNotMoved(format!(
                "snapshot accounting remains unconfirmed: {reason:?}"
            ))),
            Err(reason) => Some(ExportError::AccountingUnconfirmed(format!("{reason:?}"))),
            Ok(SnapshotAccountingDisposition::Live) => {
                let tag_name = policy.tag_name.as_ref()?;
                let release = ReleaseTag {
                    event,
                    receipt,
                    tag_name,
                    retention: policy.retention,
                };
                auto_tag_with_retry(self.tag_store.as_ref(), &release, observed_at, TAG_RETRY_BACKOFF)
                    .await
                    .err()
                    .map(|error| {
                        ExportError::TagNotMoved(format!(
                            "snapshot {} is published but tag {} was not moved: {error}",
                            receipt.digest,
                            tag_name.as_str()
                        ))
                    })
            }
            Ok(_) => None,
        }
    }
}

/// An accounting refusal as an export failure. An unavailable store is retried by the release's next delivery, which
/// resumes from the capture's record: nothing is reserved before the reservation, and a bound capture is not exported
/// again. Any other refusal is final.
fn accounting_failure(step: &str, reason: SnapshotAccountingRefusal) -> ExportError {
    settle_or_defer(
        reason == SnapshotAccountingRefusal::Backend,
        format!("{step}: {reason:?}"),
    )
}

/// A failure the release's next delivery can finish defers it; any other is final.
fn settle_or_defer(transient: bool, reason: String) -> ExportError {
    if transient {
        ExportError::Deferred(reason)
    } else {
        ExportError::Permanent(reason)
    }
}

fn security_error_to_export(failure: SecurityError) -> ExportError {
    match failure {
        // The capture is bound, so the next delivery reruns the pipeline without exporting again.
        failure if failure.is_transient() => ExportError::Deferred(failure.to_string()),
        SecurityError::Trivy(error) => ExportError::ScanRejected(error.to_string()),
        SecurityError::Extraction(error) => ExportError::ScanRejected(error.to_string()),
        other => ExportError::Permanent(other.to_string()),
    }
}
