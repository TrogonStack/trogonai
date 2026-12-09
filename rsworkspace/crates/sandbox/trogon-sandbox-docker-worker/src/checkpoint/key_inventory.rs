//! Which key sealed each checkpoint in a registry, so an operator knows when
//! an old key can be retired.
//!
//! Every pushed artifact keeps a staging tag named after its digest, and a
//! checkpoint's layer records the algorithm and key id that sealed it. Reading
//! each manifest is enough: no archive is downloaded or opened.

use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt as _, stream};

use trogon_sandbox_contract::{ArtifactType, OciArtifactRef};
use trogon_sandbox_oci::{Annotations, OciClient, OciError, RegistryHost, digest_from_staging_tag};

use super::constants::{ENCRYPTION_ANNOTATION, KEY_ID_ANNOTATION, MANIFEST_READS_IN_FLIGHT};
use super::is_checkpoint_layer;

/// What sealed one checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckpointSeal {
    /// Pushed without encryption.
    Unencrypted,
    /// Sealed with `algorithm` under the key whose fingerprint is `key_id`.
    /// A key id is missing only from an archive no worker can open.
    Sealed { algorithm: String, key_id: Option<String> },
}

/// The checkpoints found, grouped by what sealed them.
#[derive(Debug, Default)]
pub struct CheckpointKeyInventory {
    pub checkpoints: BTreeMap<CheckpointSeal, Vec<OciArtifactRef>>,
    /// Artifacts whose manifest could not be read, with the reason.
    pub unreadable: Vec<(OciArtifactRef, String)>,
}

/// What sealed the checkpoint whose layers carry `layer_annotations`, or
/// `None` when no layer is a checkpoint layer.
pub fn checkpoint_seal(layer_annotations: &[Annotations]) -> Option<CheckpointSeal> {
    let layer = layer_annotations
        .iter()
        .find(|annotations| is_checkpoint_layer(annotations))?;
    Some(match layer.get(ENCRYPTION_ANNOTATION) {
        None => CheckpointSeal::Unencrypted,
        Some(algorithm) => CheckpointSeal::Sealed {
            algorithm: algorithm.clone(),
            key_id: layer.get(KEY_ID_ANNOTATION).cloned(),
        },
    })
}

/// Reads every checkpoint in `repositories` of `registry`.
///
/// A repository whose tags cannot be listed fails the whole inventory, since
/// a partial answer would say a key is unused when it may not be. An artifact
/// that is not a rootfs artifact, or not a checkpoint, is skipped.
pub async fn checkpoint_key_inventory(
    client: &OciClient,
    registry: &RegistryHost,
    repositories: &[String],
) -> Result<CheckpointKeyInventory, OciError> {
    let mut inventory = CheckpointKeyInventory::default();
    // A tenant's current and legacy repositories can be the same one.
    let repositories: BTreeSet<&String> = repositories.iter().collect();
    for repository in repositories {
        let artifacts: Vec<_> = client
            .list_tags(registry, repository)
            .await?
            .iter()
            .filter_map(|tag| digest_from_staging_tag(tag))
            .map(|digest| OciArtifactRef {
                registry: registry.as_str().to_owned(),
                repository: repository.clone(),
                digest,
                artifact_type: ArtifactType::SandboxRootfsV1,
            })
            .collect();
        let mut manifests = stream::iter(artifacts)
            .map(|artifact| async move {
                let manifest = client.head_manifest(&artifact).await;
                (artifact, manifest)
            })
            .buffer_unordered(MANIFEST_READS_IN_FLIGHT);
        while let Some((artifact, manifest)) = manifests.next().await {
            match manifest {
                Ok(manifest) => {
                    if let Some(seal) = checkpoint_seal(&manifest.layer_annotations) {
                        inventory.checkpoints.entry(seal).or_default().push(artifact);
                    }
                }
                Err(OciError::UnsupportedMediaType(_)) => {}
                Err(error) => inventory.unreadable.push((artifact, error.to_string())),
            }
        }
    }
    // Reads finish in any order; list them in a stable one.
    for checkpoints in inventory.checkpoints.values_mut() {
        checkpoints.sort_by_key(OciArtifactRef::allowlist_string);
    }
    inventory
        .unreadable
        .sort_by_key(|(artifact, _)| artifact.allowlist_string());
    Ok(inventory)
}

#[cfg(test)]
mod tests;
