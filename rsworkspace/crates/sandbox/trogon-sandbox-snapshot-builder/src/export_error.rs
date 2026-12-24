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
    /// The broker has not confirmed accounting for a published snapshot whose release asked for no tag, so there is
    /// no tag to name.
    #[error("snapshot published but accounting remains unconfirmed: {0}")]
    AccountingUnconfirmed(String),
    #[error("an earlier attempt at this release stopped before binding its snapshot; the capture was abandoned")]
    Interrupted,
    /// A step failed in a way the next delivery can finish: the release stays in the stream, and its next delivery
    /// resumes from the capture's accounting record without exporting again. After `RELEASE_MAX_DELIVERIES` the
    /// failure is final.
    #[error("the release will be delivered again: {0}")]
    Deferred(String),
    /// An unbound capture whose exporter stopped was not abandoned. Left pending it refuses every deletion claim for
    /// the tenant, so unlike `Deferred` the release keeps coming back until a delivery abandons it.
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
            Self::AccountingUnconfirmed(_) => "accounting_unconfirmed",
            Self::Interrupted => "interrupted",
            Self::Deferred(_) => "deferred",
            Self::AbandonDeferred(_) => "abandon_deferred",
        }
    }
}
