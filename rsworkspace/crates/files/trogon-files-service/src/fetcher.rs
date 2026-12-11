//! What the worker asks a provider for. No production fetcher exists yet: the
//! `fake-fetcher` feature adds `FakeFetcher`, which serves files a test
//! registered. Real provider fetching through workload-held grants (ADR#0109)
//! comes later.

use std::future::Future;

use bytes::Bytes;
use trogon_files_domain::domain::{
    ConnectionResourceName, DeclaredFile, FileImportId, ProviderFileRef, ProviderLocation, RecordableFailureReason,
    Sha256Digest,
};

/// One fetch of one attempt.
#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub file_import_id: FileImportId,
    pub provider_ref: ProviderFileRef,
    pub location_hint: Option<ProviderLocation>,
    pub connection: ConnectionResourceName,
    pub declared: DeclaredFile,
    /// The import's size cap; a fetcher stops reading past it.
    pub max_bytes: u64,
}

/// The bytes a provider returned, with what the provider asserted about them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedFile {
    pub bytes: Bytes,
    pub media_type: Option<String>,
    /// The size the provider announced before sending, when it announced one.
    pub announced_size: Option<u64>,
    /// The SHA-256 the provider asserts, when it asserts one.
    pub announced_digest: Option<Sha256Digest>,
}

/// Why a fetch produced no file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    /// The provider gave an answer that another delivery will not change.
    #[error("provider refused the fetch ({reason:?}): {detail}")]
    Final {
        reason: RecordableFailureReason,
        detail: String,
    },
    /// The provider or the path to it failed; a later delivery may succeed.
    /// The last delivery records `reason`.
    #[error("fetch failed ({reason:?}), a redelivery may succeed: {detail}")]
    Transient {
        reason: RecordableFailureReason,
        detail: String,
    },
}

impl FetchError {
    pub fn reason(&self) -> RecordableFailureReason {
        match self {
            Self::Final { reason, .. } | Self::Transient { reason, .. } => *reason,
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::Final { detail, .. } | Self::Transient { detail, .. } => detail,
        }
    }
}

pub trait Fetcher: Send + Sync + 'static {
    fn fetch(&self, request: &FetchRequest) -> impl Future<Output = Result<FetchedFile, FetchError>> + Send;
}

#[cfg(any(test, feature = "fake-fetcher"))]
mod fake;
#[cfg(any(test, feature = "fake-fetcher"))]
pub use fake::FakeFetcher;

#[cfg(test)]
mod tests;
