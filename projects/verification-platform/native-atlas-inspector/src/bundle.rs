use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use trogon_atlas_client::{attested, manifest};
use trogon_atlas_core::{
    attested_bundle,
    attested_signing::{TrustedKey, TrustedKeys},
    entity_content_hash,
};

use crate::{Failure, OWNER_REVISION, encode, read_input};

const MAX_BUNDLE_BYTES: usize = 4 << 20;
const MAX_PUBLIC_KEY_BYTES: usize = 4 << 10;
#[cfg(feature = "native-storage")]
const MAX_AGGREGATE_BYTES: usize = 8 << 20;

#[derive(Serialize)]
struct BundleInspection {
    schema: u32,
    owner_revision: &'static str,
    input_kind: &'static str,
    authenticity: &'static str,
    approval: &'static str,
    source_correspondence: &'static str,
    mathematical_verification: bool,
    snapshot_entry_correspondence: &'static str,
    snapshot_identity_correspondence: &'static str,
    storage_key_correspondence: &'static str,
    owner_verification: Value,
    scope: Value,
    state: Value,
    sources: Vec<Source>,
    snapshot_entries: Vec<SnapshotCorrespondence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_analysis: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_keys: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot_verification: Option<Value>,
}

#[derive(Serialize)]
struct Source {
    role: &'static str,
    sha256: String,
    entities: Vec<Value>,
}

#[derive(Serialize)]
struct SnapshotCorrespondence {
    source_role: &'static str,
    entity_index: usize,
    entry: Value,
    entity_content_hash: String,
}

pub(super) fn inspect(
    bundle_path: &Path,
    key_path: &Path,
    analyze: bool,
    check_storage_keys: bool,
    snapshot_paths: Option<(&Path, &Path)>,
) -> Result<Vec<u8>, Failure> {
    let bundle_bytes = read_input(bundle_path, MAX_BUNDLE_BYTES)?;
    let public_bytes = read_input(key_path, MAX_PUBLIC_KEY_BYTES)?;
    if snapshot_paths.is_some() && !check_storage_keys {
        return Err(Failure::Arguments);
    }
    #[cfg(not(feature = "native-storage"))]
    if snapshot_paths.is_some() {
        return Err(Failure::StorageUnavailable);
    }
    #[cfg(feature = "native-storage")]
    let snapshot_inputs = if let Some((response_path, manifests_path)) = snapshot_paths {
        let response = read_input(response_path, MAX_BUNDLE_BYTES)?;
        let manifests = read_input(manifests_path, MAX_BUNDLE_BYTES)?;
        if bundle_bytes.len() + response.len() + manifests.len() > MAX_AGGREGATE_BYTES {
            return Err(Failure::InputSize);
        }
        Some((response, manifests))
    } else {
        None
    };
    let public_text = std::str::from_utf8(&public_bytes).map_err(|_| Failure::TrustedKey)?;
    let key = TrustedKey::from_public_key_pem(public_text).map_err(|_| Failure::TrustedKey)?;
    let trusted = TrustedKeys::new([key]).map_err(|_| Failure::TrustedKey)?;
    let text = std::str::from_utf8(&bundle_bytes).map_err(|_| Failure::Bundle)?;
    let bundle = attested_bundle::bundle_from_json(text).map_err(|_| Failure::Bundle)?;
    let verified =
        attested_bundle::verify_trusted(&bundle, &trusted).map_err(|_| Failure::Bundle)?;
    let native_json = attested_bundle::bundle_to_json(&bundle).map_err(|_| Failure::Bundle)?;
    let native: Value = serde_json::from_str(&native_json).map_err(|_| Failure::Bundle)?;
    let mut indexed_entries = BTreeMap::new();
    for (entry_index, entry) in bundle.entries.iter().enumerate() {
        let reference = entry
            .entity
            .as_ref()
            .ok_or(Failure::SnapshotCorrespondence)?;
        let id = reference
            .id
            .as_ref()
            .ok_or(Failure::SnapshotCorrespondence)?;
        let identity = (
            reference.kind,
            id.namespace.clone(),
            id.slug.clone(),
            id.version,
        );
        if indexed_entries
            .insert(identity, (entry_index, entry))
            .is_some()
        {
            return Err(Failure::SnapshotCorrespondence);
        }
    }
    #[cfg(feature = "native-analysis")]
    let mut analysis_entities = Vec::new();
    #[cfg(feature = "native-storage")]
    let mut checked_storage_keys = crate::storage::StorageKeys::new();
    let mut sources = Vec::new();
    let mut snapshot_entries = Vec::new();
    let mut identities = BTreeSet::new();
    let mut used_entries = BTreeSet::new();
    for (role, text) in [
        ("primary", bundle.manifests.as_str()),
        ("external", bundle.external_manifests.as_str()),
    ] {
        let documents = if role == "external" && text.trim().is_empty() {
            Vec::new()
        } else {
            manifest::parse_str(text, "input").map_err(|_| Failure::Manifest)?
        };
        let mut entities = Vec::with_capacity(documents.len());
        for (entity_index, document) in documents.iter().enumerate() {
            let identity = (
                document.kind as i32,
                document.id.namespace.clone(),
                document.id.slug.clone(),
                document.id.version,
            );
            if !identities.insert(identity.clone()) {
                return Err(Failure::SnapshotCorrespondence);
            }
            let (entry_index, entry) = indexed_entries
                .get(&identity)
                .ok_or(Failure::SnapshotCorrespondence)?;
            let hash = entity_content_hash(&document.entity).map_err(|_| Failure::Manifest)?;
            if entry.content_hash != hash.to_hex() || !used_entries.insert(*entry_index) {
                return Err(Failure::SnapshotCorrespondence);
            }
            snapshot_entries.push(SnapshotCorrespondence {
                source_role: role,
                entity_index,
                entry: native
                    .get("entries")
                    .and_then(|entries| entries.get(*entry_index))
                    .ok_or(Failure::SnapshotCorrespondence)?
                    .clone(),
                entity_content_hash: hash.to_hex(),
            });
            #[cfg(feature = "native-storage")]
            if check_storage_keys {
                checked_storage_keys.check(role, entity_index, entry)?;
            }
            #[cfg(feature = "native-analysis")]
            if analyze {
                analysis_entities.push(document.entity.clone());
            }
            entities.push(
                manifest::entity_json_value(&document.entity).map_err(|_| Failure::Manifest)?,
            );
        }
        sources.push(Source {
            role,
            sha256: hex::encode(Sha256::digest(text.as_bytes())),
            entities,
        });
    }
    if used_entries.len() != bundle.entries.len() {
        return Err(Failure::SnapshotCorrespondence);
    }
    let storage_keys = if check_storage_keys {
        #[cfg(feature = "native-storage")]
        {
            Some(
                serde_json::to_value(checked_storage_keys)
                    .map_err(|_| Failure::OutputUnavailable)?,
            )
        }
        #[cfg(not(feature = "native-storage"))]
        {
            return Err(Failure::StorageUnavailable);
        }
    } else {
        None
    };
    #[cfg(feature = "native-storage")]
    let snapshot_verification = if let Some((response, manifests)) = snapshot_inputs {
        Some(
            serde_json::to_value(crate::snapshot::verify(
                &bundle, &verified, &response, &manifests,
            )?)
            .map_err(|_| Failure::FullSnapshot)?,
        )
    } else {
        None
    };
    #[cfg(not(feature = "native-storage"))]
    let snapshot_verification: Option<Value> = None;
    let native_analysis = if analyze {
        #[cfg(feature = "native-analysis")]
        {
            let scope = bundle.scope.as_ref().ok_or(Failure::AnalysisScope)?;
            Some(
                serde_json::to_value(crate::analysis::run(scope, analysis_entities)?)
                    .map_err(|_| Failure::AnalysisResponse)?,
            )
        }
        #[cfg(not(feature = "native-analysis"))]
        {
            return Err(Failure::AnalysisUnavailable);
        }
    } else {
        None
    };
    encode(&BundleInspection {
        schema: if check_storage_keys {
            4
        } else if analyze {
            3
        } else {
            2
        },
        owner_revision: OWNER_REVISION,
        input_kind: "trusted-native-bundle",
        authenticity: "authenticated",
        approval: "none",
        source_correspondence: "unproved",
        mathematical_verification: false,
        snapshot_entry_correspondence: "checked",
        snapshot_identity_correspondence: if snapshot_verification.is_some() {
            "checked"
        } else {
            "not-checked"
        },
        storage_key_correspondence: if check_storage_keys {
            "checked"
        } else {
            "not-checked"
        },
        owner_verification: attested::outcome_json(&bundle, &verified),
        scope: native.get("scope").ok_or(Failure::Bundle)?.clone(),
        state: native.get("state").ok_or(Failure::Bundle)?.clone(),
        sources,
        snapshot_entries,
        native_analysis,
        storage_keys,
        snapshot_verification,
    })
}
