//! Registers a snapshot with a quota store's accounting the way the snapshot builder does before it publishes.

use trogon_sandbox_broker::quota::QuotaStore;
use trogon_sandbox_contract::SnapshotPublished;

pub trait Accepted<T> {
    fn accepted(self) -> Result<T, Box<dyn std::error::Error>>;
}

impl<T> Accepted<T> for Result<T, trogon_sandbox_contract::SnapshotAccountingRefusal> {
    fn accepted(self) -> Result<T, Box<dyn std::error::Error>> {
        self.map_err(|refusal| format!("snapshot accounting refused: {refusal:?}").into())
    }
}

/// Reserves, binds and stages `event`, returning it with the generation the store minted.
pub async fn registered(
    quota: &dyn QuotaStore,
    mut event: SnapshotPublished,
) -> Result<SnapshotPublished, Box<dyn std::error::Error>> {
    let store = quota.snapshot_store().ok_or("no snapshot store")?;
    let capture = store
        .reserve(
            &event.tenant,
            &event.lease_id,
            &format!(
                "{}:{}:{}",
                event.lease_id.as_str(),
                event.digest,
                event.generation.as_ref().ok_or("missing generation")?
            ),
        )
        .await
        .accepted()?;
    let reference = trogon_sandbox_contract::OciArtifactRef {
        registry: "registry.example.test".into(),
        repository: trogon_sandbox_protocol::snapshot_repository_for_tenant(&event.tenant),
        digest: event.digest.clone(),
        artifact_type: event.artifact_type,
    };
    store
        .bind(
            &capture,
            reference,
            &trogon_sandbox_contract::SnapshotReceipt {
                digest: event.digest.clone(),
                artifact_type: event.artifact_type,
                bytes: event.bytes,
            },
        )
        .await
        .accepted()?;
    event.generation = Some(capture.generation);
    store.stage_publication(&event).await.accepted()?;
    Ok(event)
}
