/// Why a released snapshot was not exported, secured, or published.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("missing worker_id on lease release event")]
    MissingWorkerId,
    #[error("permanent export failure: {0}")]
    Permanent(String),
    #[error("export failed after retries: {0}")]
    Exhausted(String),
    #[error("snapshot export outcome unknown: {0}")]
    OutcomeUnknown(String),
    #[error("scan gate rejected publication: {0}")]
    ScanRejected(String),
    #[error("snapshot published but tag not moved: {0}")]
    TagNotMoved(String),
    #[error("an earlier attempt at this release stopped before binding its snapshot; the capture was abandoned")]
    Interrupted,
    /// The release stays in the stream, and its next delivery abandons the unbound capture.
    #[error("an unbound snapshot capture was not abandoned; the release will be delivered again: {0}")]
    AbandonDeferred(String),
}

impl ExportError {
    /// The `reason` label this failure is counted under.
    pub fn reason_label(&self) -> &'static str {
        match self {
            Self::MissingWorkerId => "missing_worker_id",
            Self::Permanent(_) => "permanent",
            Self::Exhausted(_) => "exhausted_retries",
            Self::OutcomeUnknown(_) => "outcome_unknown",
            Self::ScanRejected(_) => "scan_rejected",
            Self::TagNotMoved(_) => "tag_not_moved",
            Self::Interrupted => "interrupted",
            Self::AbandonDeferred(_) => "abandon_deferred",
        }
    }
}
