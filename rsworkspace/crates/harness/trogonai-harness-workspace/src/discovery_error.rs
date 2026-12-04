//! Why a discovery stopped without an answer.

use trogonai_harness_host::fs::FsError;

use crate::{DiscoveryCoverage, RepositoryLimitError};

/// A discovery that could not finish.
#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    /// The caller asked the listing to stop.
    #[error("the workspace listing was cancelled")]
    Cancelled,
    /// The host refused a question the listing had to ask.
    #[error(transparent)]
    Fs(#[from] FsError),
    /// Repository acquisition or decoding exhausted its trusted allowance.
    #[error(transparent)]
    ResourceLimit(#[from] RepositoryLimitError),
    /// A consumer requires complete candidate coverage.
    #[error("workspace discovery coverage is incomplete")]
    Incomplete(DiscoveryCoverage),
}
