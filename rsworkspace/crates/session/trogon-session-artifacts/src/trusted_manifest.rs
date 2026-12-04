use trogonai_proto::session_contracts::trogonai::session::sessions::artifacts::v1alpha1::GetChunkManifestResponse;
use trogonai_proto::session_contracts::trogonai::session::sessions::v1alpha1::StoredArtifact;

use crate::constants::SHA256;
use crate::{ChunkManifest, ChunkManifestError};

/// A chunk manifest the caller has established against the event log.
///
/// The store serves the manifest, and a store serving wrong bytes will serve a manifest that agrees
/// with them. So the only way to get one is [`establish`](Self::establish), which compares it to
/// the size and manifest digest on the logged `StoredArtifact`. Ranges are then checked against it
/// with [`check_range`](crate::check_range), once per artifact rather than once per range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedManifest(ChunkManifest);

#[derive(Debug, thiserror::Error)]
pub enum TrustedManifestError {
    /// The log recorded the artifact without chunk hashing, so no range of it can be checked.
    #[error("the artifact was recorded without a chunk manifest")]
    NoManifest,
    #[error("the logged hash algorithm {0:?} is not supported")]
    UnsupportedAlgorithm(String),
    #[error("the served manifest is malformed")]
    Manifest(#[from] ChunkManifestError),
    /// The store served a manifest the event log did not record.
    #[error("the served manifest does not match the manifest digest on the event log")]
    ManifestMismatch,
    #[error("the served manifest uses chunks of {served} bytes, but the log recorded {logged}")]
    ChunkSizeMismatch { logged: u64, served: u64 },
    /// The manifest digest covers only the chunk digests, so the size the store reports is
    /// checked against the log on its own.
    #[error("the served manifest describes {served} bytes, but the log recorded {logged}")]
    SizeMismatch { logged: u64, served: u64 },
}

impl TrustedManifest {
    /// Steps 1 and 2 of the caller's check: `logged` is the `StoredArtifact` from the session's own
    /// history, which the store did not supply, and `served` must agree with it.
    pub fn establish(logged: &StoredArtifact, served: &GetChunkManifestResponse) -> Result<Self, TrustedManifestError> {
        let chunks = logged.chunks.as_option().ok_or(TrustedManifestError::NoManifest)?;
        if chunks.algorithm != SHA256 {
            return Err(TrustedManifestError::UnsupportedAlgorithm(chunks.algorithm.clone()));
        }
        let logged_digest = chunks.manifest_digest.as_option();
        if let Some(digest) = logged_digest.filter(|digest| digest.algorithm != SHA256) {
            return Err(TrustedManifestError::UnsupportedAlgorithm(digest.algorithm.clone()));
        }
        let manifest = ChunkManifest::from_wire(served)?;
        if logged_digest.map(|digest| digest.value.as_slice()) != Some(manifest.digest().as_slice()) {
            return Err(TrustedManifestError::ManifestMismatch);
        }
        if manifest.chunk_size().get() != chunks.chunk_size_bytes {
            return Err(TrustedManifestError::ChunkSizeMismatch {
                logged: chunks.chunk_size_bytes,
                served: manifest.chunk_size().get(),
            });
        }
        if manifest.size_bytes() != logged.size_bytes {
            return Err(TrustedManifestError::SizeMismatch {
                logged: logged.size_bytes,
                served: manifest.size_bytes(),
            });
        }
        Ok(Self(manifest))
    }

    pub fn manifest(&self) -> &ChunkManifest {
        &self.0
    }
}
