use trogon_session_artifacts::{ChunkManifest, TrustedManifest};
use trogonai_proto::session_contracts::trogonai::session::sessions::v1alpha1::StoredArtifact;

/// What `ArtifactRecorded` put on the log for `manifest`.
pub fn recorded(manifest: &ChunkManifest) -> StoredArtifact {
    StoredArtifact {
        size_bytes: manifest.size_bytes(),
        chunks: manifest.content_chunks().into(),
        ..Default::default()
    }
}

/// `manifest` served by an honest store and established against its own log record.
pub fn trusted(manifest: &ChunkManifest) -> TrustedManifest {
    TrustedManifest::establish(&recorded(manifest), &manifest.to_wire("a1")).unwrap()
}
