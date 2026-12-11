//! Reads a `FileImport` stream and folds it into state. The worker, the
//! sweeper and the `GetFileImport` query all read through here, under their
//! own principals, and only ever touch the events stream: no snapshot bucket,
//! no direct get and no projection.

use async_nats::jetstream;
use trogon_decider::Evolve;
use trogon_decider_nats::{StreamStoreError, StreamSubjectResolver, read_subject_stream};
use trogon_decider_runtime::{
    EventDecodeOutcome, ReadFrom, ReadStreamRequest, ReadStreamResponse, StreamPosition, StreamRead,
};
use trogon_files_domain::domain::FileImportId;
use trogon_files_domain::{EvolveError, FileImportState};
use trogonai_proto::files::imports::{FileImportEventPayloadError, v1alpha1};

use crate::subjects::{FileImportSubjectError, FileImportSubjects};

#[derive(Debug, Clone)]
pub struct FileImportReader {
    events: jetstream::stream::Stream,
    subjects: FileImportSubjects,
}

/// An import's state as of `position`, the sequence of its last event.
#[derive(Debug, Clone, Default)]
pub struct LoadedImport {
    pub state: FileImportState,
    pub position: Option<StreamPosition>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadImportError {
    #[error(transparent)]
    Subject(#[from] FileImportSubjectError),
    #[error("failed to read file import events: {0}")]
    Read(#[from] StreamStoreError),
    #[error("failed to decode file import event at {position}: {source}")]
    Decode {
        position: StreamPosition,
        #[source]
        source: FileImportEventPayloadError,
    },
    #[error("event at {position} is not a file import event")]
    Foreign { position: StreamPosition },
    #[error("failed to fold file import event at {position}: {source}")]
    Evolve {
        position: StreamPosition,
        #[source]
        source: EvolveError,
    },
}

impl ReadImportError {
    /// Whether no read, by this version or a newer one, could succeed: only
    /// an invalid import subject. A store failure may pass, and a foreign,
    /// undecodable or unfoldable event may come from a newer event format.
    pub fn is_permanent(&self) -> bool {
        matches!(self, Self::Subject(FileImportSubjectError::Subject(_)))
    }
}

impl FileImportReader {
    pub fn new(events: jetstream::stream::Stream, subjects: FileImportSubjects) -> Self {
        Self { events, subjects }
    }

    pub fn subjects(&self) -> &FileImportSubjects {
        &self.subjects
    }

    pub fn events_stream(&self) -> &jetstream::stream::Stream {
        &self.events
    }

    /// Folds every event of `file_import_id` into state. An import nobody
    /// asked for loads as the default state with no position.
    pub async fn load(&self, file_import_id: &FileImportId) -> Result<LoadedImport, ReadImportError> {
        let response = self
            .read_stream(ReadStreamRequest {
                stream_id: file_import_id,
                from: ReadFrom::Beginning,
            })
            .await?;
        let mut state = FileImportState::default();
        for stored in &response.events {
            let position = stored.stream_position;
            let event = match stored
                .decode::<v1alpha1::FileImportEvent>()
                .map_err(|source| ReadImportError::Decode { position, source })?
            {
                EventDecodeOutcome::Decoded(event) => event,
                EventDecodeOutcome::Skipped => return Err(ReadImportError::Foreign { position }),
            };
            state = state
                .evolve(&event)
                .map_err(|source| ReadImportError::Evolve { position, source })?;
        }
        Ok(LoadedImport {
            state,
            position: response.current_position,
        })
    }
}

impl StreamRead<FileImportId> for FileImportReader {
    type Error = ReadImportError;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, FileImportId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        let subject_state = self
            .subjects
            .resolve_subject_state(&self.events, request.stream_id)
            .await?;
        let Some(current_position) = subject_state.current_position else {
            return Ok(ReadStreamResponse {
                current_position: None,
                events: Vec::new(),
            });
        };
        let from_sequence = match request.from {
            ReadFrom::Beginning => 1,
            ReadFrom::Position(position) => position.as_u64(),
        };
        let events = read_subject_stream(
            &self.events,
            request.stream_id.as_str(),
            subject_state.subject.as_str(),
            from_sequence,
            current_position.as_u64(),
        )
        .await?;
        Ok(ReadStreamResponse {
            current_position: Some(current_position),
            events,
        })
    }
}
