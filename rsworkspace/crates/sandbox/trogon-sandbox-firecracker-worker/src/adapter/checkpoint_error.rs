use std::fmt;

use trogon_sandbox_contract::SnapshotExportError;

/// Why a running lease could not be checkpointed.
#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("this worker does not hold the lease")]
    NotHeld,
    #[error("{0}")]
    Unsupported(String),
    #[error("checkpointing the microVM failed: {0}")]
    Failed(String),
}

impl CheckpointError {
    pub fn to_wire(&self) -> SnapshotExportError {
        let message = self.to_string();
        match self {
            Self::Unsupported(_) => SnapshotExportError::Unsupported { message },
            Self::NotHeld | Self::Failed(_) => SnapshotExportError::Permanent { message },
        }
    }
}

pub(super) fn failed(error: impl fmt::Display) -> CheckpointError {
    CheckpointError::Failed(error.to_string())
}
