use std::path::PathBuf;

use async_nats::jetstream;
use trogon_sandbox_broker::snapshot_capture_status::{NatsKvSnapshotCaptureStatusStore, SnapshotCaptureStatusStore};
use trogon_sandbox_broker::snapshot_location::locate_snapshot_repository;
use trogon_sandbox_contract::{ArtifactType, Digest, LeaseId, OciArtifactRef, SnapshotCaptureStatus, TenantId};
use trogon_sandbox_docker_worker::{CheckpointKey, CheckpointKeyInventory, CheckpointSeal, checkpoint_key_inventory};
use trogon_sandbox_oci::{OciClient, OciClientConfig, RegistryHost};
use trogon_sandbox_protocol::{legacy_snapshot_repository_for_tenant, snapshot_repository_for_tenant};

use crate::{AdminError, Console};

/// Where to delete a snapshot artifact from.
pub struct SnapshotDeleteRequest {
    pub registry: RegistryHost,
    pub insecure_registry: bool,
    pub tenant: TenantId,
    pub digest: Digest,
    pub artifact_type: ArtifactType,
}

/// Deletes a snapshot artifact by digest straight from the registry.
pub async fn delete(request: SnapshotDeleteRequest, console: &mut Console<'_>) -> Result<(), AdminError> {
    let SnapshotDeleteRequest {
        registry,
        insecure_registry,
        tenant,
        digest,
        artifact_type,
    } = request;
    let registry_name = registry.to_string();
    let client = OciClient::new(OciClientConfig {
        insecure_registries: if insecure_registry { vec![registry] } else { vec![] },
        ..Default::default()
    })
    .map_err(AdminError::step("open OCI client"))?;

    // Same lookup the broker uses to evict, so an operator deleting by digest lands on whichever
    // of the tenant's repositories holds the artifact.
    let repository = locate_snapshot_repository(Some(&client), &registry_name, &tenant, &digest, artifact_type).await;
    let target = OciArtifactRef {
        registry: registry_name,
        repository,
        digest,
        artifact_type,
    };

    client
        .delete_artifact(&target)
        .await
        .map_err(AdminError::step("delete snapshot artifact"))?;
    console.err(format_args!("deleted {}", target.allowlist_string()))
}

/// Reports whether a lease's snapshot capture succeeded or failed.
pub async fn status(js: jetstream::Context, lease_id: &LeaseId, console: &mut Console<'_>) -> Result<(), AdminError> {
    let store = NatsKvSnapshotCaptureStatusStore::new(js)
        .await
        .map_err(AdminError::step("open snapshot capture status store"))?;
    match store
        .get(lease_id)
        .await
        .map_err(AdminError::step("read snapshot capture status"))?
    {
        Some(SnapshotCaptureStatus::Created { digest, artifact_type }) => {
            console.out(format_args!("created {digest} {artifact_type:?}"))
        }
        Some(SnapshotCaptureStatus::Failed { reason }) => console.out(format_args!("failed {reason}")),
        None => Err(AdminError::NoCaptureStatus {
            lease_id: lease_id.to_string(),
        }),
    }
}

/// Which checkpoints to list and which keys to name.
pub struct CheckpointKeysRequest {
    pub registry: RegistryHost,
    /// Tenants whose current and legacy snapshot repositories are read.
    pub tenants: Vec<TenantId>,
    /// Further repositories to read.
    pub repositories: Vec<String>,
    /// The workers' sealing key.
    pub sealing_key_file: Option<PathBuf>,
    /// The workers' decrypt-only keys.
    pub decrypt_key_files: Vec<PathBuf>,
}

/// Lists the checkpoints in the requested repositories, grouped by the key that sealed them.
pub async fn checkpoint_keys(
    client: &OciClient,
    request: CheckpointKeysRequest,
    console: &mut Console<'_>,
) -> Result<(), AdminError> {
    let CheckpointKeysRequest {
        registry,
        tenants,
        mut repositories,
        sealing_key_file,
        decrypt_key_files,
    } = request;
    for tenant in &tenants {
        repositories.push(snapshot_repository_for_tenant(tenant));
        repositories.push(legacy_snapshot_repository_for_tenant(tenant));
    }
    let key_id = |path: &PathBuf| CheckpointKey::load(path).map(|key| key.id().to_owned());
    let sealing = sealing_key_file
        .as_ref()
        .map(key_id)
        .transpose()
        .map_err(AdminError::step("load checkpoint key"))?;
    let decrypt_only = decrypt_key_files
        .iter()
        .map(key_id)
        .collect::<Result<Vec<_>, _>>()
        .map_err(AdminError::step("load checkpoint key"))?;

    let inventory = checkpoint_key_inventory(client, &registry, &repositories)
        .await
        .map_err(AdminError::step("list checkpoints"))?;
    for line in checkpoint_key_report(&inventory, sealing.as_deref(), &decrypt_only) {
        console.out(line)?;
    }
    Ok(())
}

/// The listing, one line per key and one indented line per checkpoint.
pub fn checkpoint_key_report(
    inventory: &CheckpointKeyInventory,
    sealing: Option<&str>,
    decrypt_only: &[String],
) -> Vec<String> {
    let mut lines = Vec::new();
    if inventory.checkpoints.is_empty() {
        lines.push("no checkpoints found".to_owned());
    }
    for (seal, checkpoints) in &inventory.checkpoints {
        let heading = match seal {
            CheckpointSeal::Unencrypted => "unencrypted".to_owned(),
            CheckpointSeal::Sealed {
                algorithm,
                key_id: None,
            } => format!("{algorithm}, no key id"),
            CheckpointSeal::Sealed {
                algorithm,
                key_id: Some(id),
            } => {
                let role = if sealing == Some(id.as_str()) {
                    "sealing key"
                } else if decrypt_only.iter().any(|known| known == id) {
                    "decrypt-only key"
                } else {
                    "key not configured"
                };
                format!("key {id} ({role}, {algorithm})")
            }
        };
        lines.push(format!("{heading}: {} checkpoint(s)", checkpoints.len()));
        lines.extend(
            checkpoints
                .iter()
                .map(|checkpoint| format!("  {}", checkpoint.allowlist_string())),
        );
    }
    if !inventory.unreadable.is_empty() {
        lines.push(format!(
            "unreadable: {} artifact(s), which may be checkpoints",
            inventory.unreadable.len()
        ));
        lines.extend(
            inventory
                .unreadable
                .iter()
                .map(|(artifact, reason)| format!("  {}: {reason}", artifact.allowlist_string())),
        );
    }
    lines
}
