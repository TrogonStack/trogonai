use std::io;

use crate::MachineError;

#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    #[error("host I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("machine failed: {0}")]
    Machine(#[from] MachineError),
    #[error("invalid disk manifest: {0}")]
    Manifest(#[from] serde_json::Error),
    #[error("invalid packed disk geometry or layout")]
    Disk,
    #[error("packed disk content digest mismatch")]
    Digest,
    #[error("invalid or unsupported machine configuration")]
    Configuration,
    #[error("invalid artifact size or type: {0}")]
    Artifact(std::path::PathBuf),
}
