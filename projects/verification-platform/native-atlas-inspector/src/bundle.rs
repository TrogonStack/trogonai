use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use trogon_atlas_client::attested;
use trogon_atlas_core::{
    attested_bundle,
    attested_signing::{TrustedKey, TrustedKeys},
};

use crate::{Failure, OWNER_REVISION, encode, native_entities, read_input};

const MAX_BUNDLE_BYTES: usize = 4 << 20;
const MAX_PUBLIC_KEY_BYTES: usize = 4 << 10;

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
    owner_verification: Value,
    scope: Value,
    state: Value,
    sources: Vec<Source>,
}

#[derive(Serialize)]
struct Source {
    role: &'static str,
    sha256: String,
    entities: Vec<Value>,
}

pub(super) fn inspect(bundle_path: &Path, key_path: &Path) -> Result<Vec<u8>, Failure> {
    let bundle_bytes = read_input(bundle_path, MAX_BUNDLE_BYTES)?;
    let public_bytes = read_input(key_path, MAX_PUBLIC_KEY_BYTES)?;
    let public_text = std::str::from_utf8(&public_bytes).map_err(|_| Failure::TrustedKey)?;
    let key = TrustedKey::from_public_key_pem(public_text).map_err(|_| Failure::TrustedKey)?;
    let trusted = TrustedKeys::new([key]).map_err(|_| Failure::TrustedKey)?;
    let text = std::str::from_utf8(&bundle_bytes).map_err(|_| Failure::Bundle)?;
    let bundle = attested_bundle::bundle_from_json(text).map_err(|_| Failure::Bundle)?;
    let verified =
        attested_bundle::verify_trusted(&bundle, &trusted).map_err(|_| Failure::Bundle)?;
    let native_json = attested_bundle::bundle_to_json(&bundle).map_err(|_| Failure::Bundle)?;
    let native: Value = serde_json::from_str(&native_json).map_err(|_| Failure::Bundle)?;
    let primary = native_entities(&bundle.manifests)?;
    let external = if bundle.external_manifests.trim().is_empty() {
        Vec::new()
    } else {
        native_entities(&bundle.external_manifests)?
    };
    encode(&BundleInspection {
        schema: 1,
        owner_revision: OWNER_REVISION,
        input_kind: "trusted-native-bundle",
        authenticity: "authenticated",
        approval: "none",
        source_correspondence: "unproved",
        mathematical_verification: false,
        snapshot_entry_correspondence: "not-checked",
        owner_verification: attested::outcome_json(&bundle, &verified),
        scope: native.get("scope").ok_or(Failure::Bundle)?.clone(),
        state: native.get("state").ok_or(Failure::Bundle)?.clone(),
        sources: vec![
            Source {
                role: "primary",
                sha256: hex::encode(Sha256::digest(bundle.manifests.as_bytes())),
                entities: primary,
            },
            Source {
                role: "external",
                sha256: hex::encode(Sha256::digest(bundle.external_manifests.as_bytes())),
                entities: external,
            },
        ],
    })
}
