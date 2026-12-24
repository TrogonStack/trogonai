use serde::Serialize;
use std::path::PathBuf;
use trogon_sandbox_contract::Digest;

#[derive(Serialize)]
pub(crate) struct ImageArtifact {
    pub(crate) path: PathBuf,
    pub(crate) digest: Digest,
}
