use trogon_sandbox_contract::{Digest, TenantId};

use super::snapshot_removal_error::SnapshotRemovalError;
use crate::snapshot_accounting::{SnapshotAccountingStore, SnapshotDeletionClaim};
use crate::snapshot_catalog::ArtifactDeleter;
use crate::snapshot_live::LiveSnapshotStore;

pub async fn remove_accounted_snapshot(
    accounting: &SnapshotAccountingStore,
    live: &dyn LiveSnapshotStore,
    deleter: &dyn ArtifactDeleter,
    tenant: &TenantId,
    digest: &Digest,
) -> Result<Option<SnapshotDeletionClaim>, SnapshotRemovalError> {
    let claim = accounting
        .claim_delete(tenant, digest)
        .await
        .map_err(SnapshotRemovalError::ClaimRefused)?;
    let Some(claim) = claim else {
        if let Some((entry, revision, true)) = accounting
            .projection(tenant, digest)
            .await
            .map_err(SnapshotRemovalError::ReconciliationRefused)?
        {
            live.remove_at(digest, &entry, revision).await?;
        }
        if live.get_owned(tenant, digest).await?.is_some() {
            return Err(SnapshotRemovalError::LegacyOwnership);
        }
        return Ok(None);
    };
    if claim.reference.repository != trogon_sandbox_protocol::snapshot_repository_for_tenant(tenant) {
        return Err(SnapshotRemovalError::LegacyRepository);
    }
    finish_deletion(accounting, live, deleter, claim).await.map(Some)
}

/// Deletes a claimed snapshot from the registry, then completes its accounting and drops it from the live set.
pub(super) async fn finish_deletion(
    accounting: &SnapshotAccountingStore,
    live: &dyn LiveSnapshotStore,
    deleter: &dyn ArtifactDeleter,
    claim: SnapshotDeletionClaim,
) -> Result<SnapshotDeletionClaim, SnapshotRemovalError> {
    if let Err(error) = deleter.delete(&claim.reference).await {
        // A delete the registry refused, or never received, did not happen, so the claim is released: holding it would
        // refuse every later deletion of this digest and every capture for the tenant. A delete that got no answer
        // may still land, so its claim is kept rather than let the digest be captured and pushed again.
        if !error.may_have_applied()
            && let Err(refusal) = accounting.release_delete(&claim).await
        {
            tracing::warn!(error = ?refusal, digest = %claim.reference.digest, "could not release a failed snapshot deletion claim");
        }
        return Err(error.into());
    }
    let completed = accounting
        .complete_delete(&claim)
        .await
        .map_err(SnapshotRemovalError::CompletionPending)?;
    live.remove_at(&claim.reference.digest, &completed.entry, completed.projection_revision)
        .await?;
    Ok(completed)
}
