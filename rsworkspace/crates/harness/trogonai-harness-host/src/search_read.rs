//! Held content acquisition for policy-aware searches.

use crate::{CancelToken, FsError, OpenedRegularFile};
use async_trait::async_trait;
use std::{path::Path, sync::Arc};

/// Why a discovered file cannot be searched.
#[derive(Debug, thiserror::Error)]
pub enum SearchReadError {
    /// No supported held-read policy is installed.
    #[error("the search read policy is unavailable")]
    Unsupported,
    /// The supplied root could not be resolved.
    #[error("invalid search root: {0}")]
    InvalidRoot(String),
    /// The actual held target is outside the admitted read authority.
    #[error("the search target is not authorized")]
    Denied,
    /// The caller cancelled acquisition.
    #[error("the search was cancelled")]
    Cancelled,
    /// The host could not open or describe the file.
    #[error(transparent)]
    Host(#[from] FsError),
}

/// The result of resolving a discovered name through the held read boundary.
pub enum SearchFileRead {
    /// The authorized resource used for both scan and context.
    Opened(Arc<dyn OpenedRegularFile>),
    /// Discovery found a link beyond both declared search areas.
    OutsideSearchRoots,
}

/// Opens and authorizes each actual file before exposing its bytes.
#[async_trait]
pub trait SearchFileAccess: Send + Sync {
    /// Returns the same retained resource used for scanning and annotations.
    async fn open_file(&self, path: &Path, cancel: &CancelToken) -> Result<SearchFileRead, SearchReadError>;
}
