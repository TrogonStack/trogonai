//! Where each `FileImport` stream lives: one subject per import under
//! `trogonai.files.events.imports`.

use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError, SubjectState,
    subject_current_position,
};
use trogon_files_domain::domain::{FileImportId, FileImportIdError};

use crate::constants::FILES_EVENT_SUBJECT_PREFIX;

#[derive(Debug, Clone)]
pub struct FileImportSubjects {
    scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub enum FileImportSubjectError {
    #[error("file import subject is invalid: {0}")]
    Subject(#[from] async_nats::subject::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseImportSubjectError {
    #[error("subject '{subject}' is not a file import stream subject")]
    OutsideScope { subject: String },
    #[error(transparent)]
    FileImportId(#[from] FileImportIdError),
}

impl FileImportSubjects {
    pub fn new() -> Result<Self, SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new(FILES_EVENT_SUBJECT_PREFIX)?,
        })
    }

    pub fn scope(&self) -> &SubjectScope {
        &self.scope
    }

    /// The stream subject of `file_import_id`.
    pub fn subject(&self, file_import_id: &FileImportId) -> Result<StreamSubject, FileImportSubjectError> {
        Ok(StreamSubject::new(format!(
            "{}{file_import_id}",
            self.scope.as_prefix()
        ))?)
    }

    /// The import a stream subject belongs to.
    pub fn file_import_id(&self, subject: &str) -> Result<FileImportId, ParseImportSubjectError> {
        let outside = || ParseImportSubjectError::OutsideScope {
            subject: subject.to_owned(),
        };
        let id = subject
            .strip_prefix(self.scope.as_prefix())
            .filter(|id| !id.is_empty() && !id.contains('.'))
            .ok_or_else(outside)?;
        Ok(FileImportId::parse(id)?)
    }
}

impl StreamSubjectResolver<FileImportId> for FileImportSubjects {
    type Error = FileImportSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &FileImportId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[cfg(test)]
mod tests;
