use std::time::{Duration, SystemTime};

use tokio::time::Instant;

use bytes::Bytes;
use trogon_sandbox_contract::SnapshotDeleted;
use trogon_sandbox_protocol::subjects::SNAPSHOT_DELETED;

use super::remove_accounted_snapshot::delete_and_complete;
use crate::bus::BrokerBus;
use crate::snapshot_accounting::SnapshotAccountingStore;
use crate::snapshot_accounting::SnapshotDeletionClaim;
use crate::snapshot_catalog::ArtifactDeleter;
use crate::snapshot_live::LiveSnapshotStore;

/// Finishes the snapshot deletions whose claim has been pending `stale_after`: the broker that claimed one crashed, or
/// its registry delete got no answer, and until it finishes the tenant can capture no snapshot. `stale_after` must
/// outlast any registry delete still in flight, so a delete that lands late cannot hit a digest pushed again.
/// Returns how many it finished.
pub async fn resume_stale_deletions(
    accounting: &SnapshotAccountingStore,
    live: &dyn LiveSnapshotStore,
    deleter: &dyn ArtifactDeleter,
    bus: &dyn BrokerBus,
    now: SystemTime,
    stale_after: Duration,
) -> usize {
    // `now` was read when the sweep began; the scan below already counts toward the time since then.
    let started = Instant::now();
    let stale = match accounting.stale_deletions(now, stale_after).await {
        Ok(stale) => stale,
        Err(refusal) => {
            tracing::warn!(error = ?refusal, "could not read stale snapshot deletions");
            return 0;
        }
    };
    let mut finished = 0;
    for claim in stale {
        let (tenant, digest) = (claim.tenant.clone(), claim.reference.digest.clone());
        // A claim in the legacy shared repository needs ownership reconciliation first, as removing it directly does.
        if claim.reference.repository != trogon_sandbox_protocol::snapshot_repository_for_tenant(&tenant) {
            continue;
        }
        // Another broker sweeps the same claims; only the one whose takeover lands may delete.
        // Restamped with the time it is taken over, not when the sweep began: the scan and the deletions before it may
        // have taken minutes, and a stamp that old would let another broker take it over again while this delete is in flight.
        let claim = match accounting.take_over_deletion(&claim, now + started.elapsed()).await {
            Ok(Some(claim)) => claim,
            Ok(None) => continue,
            Err(refusal) => {
                tracing::warn!(tenant = %tenant.as_str(), digest = %digest, error = ?refusal, "could not take over a stale snapshot deletion");
                continue;
            }
        };
        // No caller waits on this deletion, so a delete that failed only for now keeps its claim and is retried once the
        // takeover goes stale; only a delete the registry refused outright is given up.
        match delete_and_complete(accounting, deleter, claim, |error| !error.is_transient()).await {
            Ok(completed) => {
                finished += 1;
                if let Err(error) = live
                    .remove_at(&digest, &completed.entry, completed.projection_revision)
                    .await
                {
                    // The claim is complete, so this sweep will not see it again; every broker's snapshot_deleted
                    // handler retries the removal.
                    tracing::warn!(tenant = %tenant.as_str(), digest = %digest, %error, "deleted snapshot projection remains pending");
                }
                publish_snapshot_deleted(bus, &completed).await;
            }
            Err(error) => {
                tracing::warn!(tenant = %tenant.as_str(), digest = %digest, %error, "stale snapshot deletion remains pending");
            }
        }
    }
    finished
}

/// Announces a finished snapshot deletion so other brokers drop it from their catalogs and live sets.
pub(crate) async fn publish_snapshot_deleted(bus: &dyn BrokerBus, claim: &SnapshotDeletionClaim) {
    let event = SnapshotDeleted {
        digest: claim.reference.digest.clone(),
        tenant: claim.tenant.clone(),
        bytes: claim.entry.bytes,
        generation: Some(claim.generation.clone()),
    };
    let published = match serde_json::to_vec(&event) {
        Ok(payload) => bus.publish(SNAPSHOT_DELETED, Bytes::from(payload)).await,
        Err(error) => Err(error.into()),
    };
    if let Err(error) = published {
        tracing::warn!(tenant = %claim.tenant.as_str(), digest = %claim.reference.digest, %error, "could not publish snapshot_deleted");
    }
}
