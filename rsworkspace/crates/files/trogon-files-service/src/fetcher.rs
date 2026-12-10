//! What the worker asks a provider for, and the only fetcher this slice ships:
//! [`FakeFetcher`], which serves files a test registered. Real provider fetching
//! through workload-held grants (ADR#0109) comes later.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use trogon_files_domain::domain::{
    ConnectionResourceName, DeclaredFile, FetchFailureReason, FileImportId, ProviderFileRef, ProviderLocation,
    RecordableFailureReason, Sha256Digest,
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

type Answers = HashMap<FileImportId, Vec<Result<FetchedFile, FetchError>>>;

/// Serves registered answers by `FileImportId`, in order, repeating the last
/// one; an unregistered import answers `NOT_FOUND`.
#[derive(Debug, Clone, Default)]
pub struct FakeFetcher {
    answers: Arc<Mutex<Answers>>,
}

impl FakeFetcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues the next answer for `file_import_id`.
    pub fn answer(&self, file_import_id: &FileImportId, answer: Result<FetchedFile, FetchError>) {
        self.lock().entry(file_import_id.clone()).or_default().push(answer);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Answers> {
        self.answers.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn next(&self, file_import_id: &FileImportId) -> Result<FetchedFile, FetchError> {
        let mut answers = self.lock();
        match answers.get_mut(file_import_id) {
            Some(queue) if queue.len() > 1 => queue.remove(0),
            Some(queue) if !queue.is_empty() => queue[0].clone(),
            _ => Err(not_found()),
        }
    }
}

fn not_found() -> FetchError {
    #[allow(clippy::expect_used)]
    let reason = RecordableFailureReason::new(FetchFailureReason::NotFound).expect("NOT_FOUND is recordable");
    FetchError::Final {
        reason,
        detail: "no answer registered".to_owned(),
    }
}

impl Fetcher for FakeFetcher {
    fn fetch(&self, request: &FetchRequest) -> impl Future<Output = Result<FetchedFile, FetchError>> + Send {
        let answer = self.next(&request.file_import_id);
        async move { answer }
    }
}

#[cfg(test)]
mod tests;
