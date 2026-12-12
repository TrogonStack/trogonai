//! The command path's view of the events stream: the same store, but a
//! history holding an event that is not a `FileImport` event fails to read
//! instead of being skipped. The runtime's replay skips such events, which
//! would let a command append to a stream the strict [`FileImportReader`]
//! refuses to load.
//!
//! [`FileImportReader`]: crate::reader::FileImportReader

use trogon_decider_nats::{JetStreamStore, JetStreamStoreError};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, EventDecodeOutcome, ReadStreamRequest,
    ReadStreamResponse, StreamAppend, StreamPosition, StreamRead,
};
use trogon_files_domain::domain::FileImportId;
use trogonai_proto::files::imports::v1alpha1;

use crate::subjects::{FileImportSubjectError, FileImportSubjects};

pub type ImportStoreError = JetStreamStoreError<FileImportSubjectError>;

#[derive(Clone)]
pub struct StrictImportStore {
    store: JetStreamStore<FileImportSubjects>,
}

#[derive(Debug, thiserror::Error)]
pub enum StrictReadError {
    #[error(transparent)]
    Read(#[from] ImportStoreError),
    #[error("event at {position} is not a file import event")]
    Foreign { position: StreamPosition },
}

impl StrictImportStore {
    pub fn new(store: JetStreamStore<FileImportSubjects>) -> Self {
        Self { store }
    }
}

/// Refuses a response that holds an event of another type. An event whose
/// type is a `FileImport` event but whose payload does not decode is left to
/// the replay, which reports it as a decode failure.
pub fn reject_foreign(response: ReadStreamResponse) -> Result<ReadStreamResponse, StrictReadError> {
    for event in &response.events {
        if let Ok(EventDecodeOutcome::Skipped) = event.decode::<v1alpha1::FileImportEvent>() {
            return Err(StrictReadError::Foreign {
                position: event.stream_position,
            });
        }
    }
    Ok(response)
}

impl StreamRead<FileImportId> for StrictImportStore {
    type Error = StrictReadError;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, FileImportId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        reject_foreign(self.store.read_stream(request).await?)
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, FileImportId>,
        max_events: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        reject_foreign(self.store.read_stream_bounded(request, max_events).await?)
    }
}

impl StreamAppend<FileImportId> for StrictImportStore {
    type Error = ImportStoreError;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, FileImportId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.store.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        StreamAppend::<FileImportId>::classify_append_failure(&self.store, error)
    }
}

#[cfg(test)]
mod tests;
