//! A fetcher that serves answers a test registered, for tests and local runs
//! until real provider fetchers land.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use trogon_files_domain::domain::{FetchFailureReason, FileImportId, RecordableFailureReason};

use super::{FetchError, FetchRequest, FetchedFile, Fetcher};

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
