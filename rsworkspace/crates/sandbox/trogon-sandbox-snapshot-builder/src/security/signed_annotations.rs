use std::collections::BTreeMap;

use trogon_sandbox_contract::EnvDigest;
use trogon_sandbox_oci::Annotations;

use super::SecurityError;

/// The manifest annotations that go into the signed payload: today the environment digest the worker stamped on
/// the snapshot. A malformed value is refused rather than signed, so a signature never vouches for a digest no
/// worker could match.
pub(crate) fn signed_annotations(manifest: &Annotations) -> Result<BTreeMap<String, String>, SecurityError> {
    let mut signed = BTreeMap::new();
    if let Some(digest) = manifest_env_digest(manifest)? {
        signed.insert(EnvDigest::ANNOTATION_KEY.to_string(), digest.as_str().to_string());
    }
    Ok(signed)
}

/// The environment digest the worker stamped on the manifest, when it stamped one. A malformed value is an error,
/// never an absent digest: the broker records the digest to place a restore without trusting the request, so a
/// missing record would silently drop that binding.
pub(crate) fn manifest_env_digest(manifest: &Annotations) -> Result<Option<EnvDigest>, SecurityError> {
    manifest
        .get(EnvDigest::ANNOTATION_KEY)
        .map(|value| {
            EnvDigest::new(value.clone()).map_err(|source| SecurityError::MalformedEnvDigest {
                key: EnvDigest::ANNOTATION_KEY,
                source,
            })
        })
        .transpose()
}

#[cfg(test)]
mod tests;
