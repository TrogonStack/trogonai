use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use trogon_atlas_client::manifest;
use trogon_atlas_core::{
    NamespaceSelection, SNAPSHOT_IDENTITY_VERSION, SnapshotHasher, SnapshotReader, SnapshotScope,
    attested_bundle, entity_content_hash, transcode,
};
use trogon_atlas_proto as pb;
use trogon_atlas_store::key::{entity_key, parse_entity_key};

use crate::Failure;

const MAX_ENTITIES: usize = 1024;
const RESPONSE_MESSAGE: &str = "trogonatlas.api.v1alpha1.GetSnapshotIdResponse";

#[derive(Serialize)]
pub(super) struct SnapshotVerification {
    execution: &'static str,
    input_scope: &'static str,
    response: Value,
    response_sha256: String,
    manifests_sha256: String,
    body_subjects: Vec<BodySubject>,
    full_body_correspondence: &'static str,
    closure_subset_correspondence: &'static str,
    signed_root_correspondence: &'static str,
    input_provenance: &'static str,
    live_database: &'static str,
    history: &'static str,
    system_metadata: &'static str,
}

#[derive(Serialize)]
struct BodySubject {
    entity_index: usize,
    entry: Value,
    canonical_key: String,
    entity_content_hash: String,
}

pub(super) fn verify(
    bundle: &pb::AttestedModelBundle,
    verified: &attested_bundle::VerifiedBundle,
    response_bytes: &[u8],
    manifests_bytes: &[u8],
) -> Result<SnapshotVerification, Failure> {
    let signed_scope = bundle.scope.as_ref().ok_or(Failure::FullSnapshotScope)?;
    let lens = signed_scope
        .lens
        .as_ref()
        .ok_or(Failure::FullSnapshotScope)?;
    let state = bundle.state.as_ref().ok_or(Failure::FullSnapshotScope)?;
    if !verified.completeness.is_complete()
        || !verified.unresolved.is_empty()
        || verified.authenticity.as_str() != "authenticated"
        || verified.digest.to_hex() != bundle.bundle_digest
        || state.mode != pb::attested_state::Mode::Current as i32
        || !lens.unrestricted
        || !lens.namespaces.is_empty()
    {
        return Err(Failure::FullSnapshotScope);
    }
    let response_text = std::str::from_utf8(response_bytes).map_err(|_| Failure::FullSnapshot)?;
    let response: pb::GetSnapshotIdResponse =
        transcode::message_from_json(RESPONSE_MESSAGE, response_text)
            .map_err(|_| Failure::FullSnapshot)?;
    let response_scope = response.scope.as_ref().ok_or(Failure::FullSnapshotScope)?;
    if response.identity_version != SNAPSHOT_IDENTITY_VERSION
        || response.truncated
        || !response_scope.owner.is_empty()
        || !response_scope.namespaces.is_empty()
        || response_scope.branch != signed_scope.branch
    {
        return Err(Failure::FullSnapshotScope);
    }
    if response.entries.len() > MAX_ENTITIES
        || response.entries.len() != response.entity_count as usize
        || response.entity_count != state.snapshot_entity_count
    {
        return Err(Failure::FullSnapshot);
    }
    let canonical = transcode::message_to_json(RESPONSE_MESSAGE, &response)
        .map_err(|_| Failure::FullSnapshot)?;
    let canonical: Value = serde_json::from_str(&canonical).map_err(|_| Failure::FullSnapshot)?;
    let mut entries = BTreeMap::new();
    let mut previous: Option<&str> = None;
    for (index, entry) in response.entries.iter().enumerate() {
        if previous.is_some_and(|key| key >= entry.key.as_str()) {
            return Err(Failure::FullSnapshot);
        }
        previous = Some(&entry.key);
        let reference = entry.entity.as_ref().ok_or(Failure::FullSnapshot)?;
        let id = reference.id.as_ref().ok_or(Failure::FullSnapshot)?;
        let (kind, parsed) = parse_entity_key(&entry.key).ok_or(Failure::FullSnapshot)?;
        if id.version == 0
            || reference.kind != kind as i32
            || *id != parsed
            || entity_key(kind, id) != entry.key
            || entries.insert(entry.key.clone(), (index, entry)).is_some()
        {
            return Err(Failure::FullSnapshot);
        }
    }
    let text = std::str::from_utf8(manifests_bytes).map_err(|_| Failure::Manifest)?;
    let documents = manifest::parse_str(text, "snapshot").map_err(|_| Failure::Manifest)?;
    if documents.len() > MAX_ENTITIES || documents.len() != response.entries.len() {
        return Err(Failure::FullSnapshot);
    }
    let mut hasher = SnapshotHasher::new();
    let mut body_subjects = Vec::with_capacity(documents.len());
    let mut full_view = BTreeMap::new();
    for (entity_index, document) in documents.iter().enumerate() {
        let key = entity_key(document.kind, &document.id);
        let (entry_index, entry) = entries.remove(&key).ok_or(Failure::FullSnapshot)?;
        let reference = entry.entity.as_ref().ok_or(Failure::FullSnapshot)?;
        let hash = entity_content_hash(&document.entity).map_err(|_| Failure::Manifest)?;
        if reference.kind != document.kind as i32
            || reference.id.as_ref() != Some(&document.id)
            || hash.to_hex() != entry.content_hash
        {
            return Err(Failure::FullSnapshot);
        }
        hasher
            .insert(key.clone(), hash)
            .map_err(|_| Failure::FullSnapshot)?;
        full_view.insert(key.clone(), entry);
        body_subjects.push(BodySubject {
            entity_index,
            entry: canonical
                .get("entries")
                .and_then(|entries| entries.get(entry_index))
                .ok_or(Failure::FullSnapshot)?
                .clone(),
            canonical_key: key,
            entity_content_hash: hash.to_hex(),
        });
    }
    if !entries.is_empty() || hasher.len() != state.snapshot_entity_count as usize {
        return Err(Failure::FullSnapshot);
    }
    for entry in &bundle.entries {
        let full = full_view.get(&entry.key).ok_or(Failure::FullSnapshot)?;
        if full.content_hash != entry.content_hash || full.entity != entry.entity {
            return Err(Failure::FullSnapshot);
        }
    }
    let scope = SnapshotScope::new(SnapshotReader::Everything, NamespaceSelection::Readable);
    let actual = hasher.finish(&scope).to_hex();
    if actual != response.snapshot_id || actual != state.snapshot_id {
        return Err(Failure::FullSnapshot);
    }
    Ok(SnapshotVerification {
        execution: "executed",
        input_scope: "supplied-current-full-view",
        response: canonical,
        response_sha256: hex::encode(Sha256::digest(response_bytes)),
        manifests_sha256: hex::encode(Sha256::digest(manifests_bytes)),
        body_subjects,
        full_body_correspondence: "checked",
        closure_subset_correspondence: "checked",
        signed_root_correspondence: "matched",
        input_provenance: "supplied-not-attested",
        live_database: "not-checked",
        history: "not-checked",
        system_metadata: "excluded-by-owner",
    })
}
