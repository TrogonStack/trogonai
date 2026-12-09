#[derive(Debug, thiserror::Error)]
pub(crate) enum EvidenceError {
    #[error("Celesto evidence store I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("Celesto evidence store is unreadable: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Celesto evidence store format is unsupported")]
    Version,
    #[error("Celesto evidence record belongs to another attempt")]
    IdentityMismatch,
    #[error("Celesto create was already recorded for this attempt")]
    CreateAlreadyRecorded,
    #[error("Celesto evidence record is missing")]
    Missing,
}
