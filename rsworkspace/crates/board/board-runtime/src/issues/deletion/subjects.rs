//! Subject resolver for the deletion process manager and its fence commands.
//!
//! The board aggregate resolver refuses thread and artifact subjects once their
//! issue is deleted, which is exactly when the fences must be written, so the
//! process manager resolves its own subjects. A stream id is the subject below
//! the board events prefix: `{board}.{family}.{id}`.

use async_nats::jetstream::stream::Stream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError, SubjectState,
    subject_current_position,
};

use super::constants::{EVENTS_SCOPE, FAMILIES};

#[derive(Clone)]
pub(super) struct DeletionSubjects {
    scope: SubjectScope,
}

impl DeletionSubjects {
    pub(super) fn new() -> Result<Self, SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new(EVENTS_SCOPE)?,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum DeletionSubjectError {
    #[error("invalid deletion stream id")]
    InvalidId,
    #[error(transparent)]
    Subject(#[from] async_nats::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

impl StreamSubjectResolver<str> for DeletionSubjects {
    type Error = DeletionSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(&self, stream: &Stream, id: &str) -> Result<SubjectState, Self::Error> {
        let tokens: Vec<&str> = id.split('.').collect();
        let valid = matches!(tokens.as_slice(), [board, family, issue]
            if !board.is_empty() && !issue.is_empty() && FAMILIES.contains(family));
        if !valid {
            return Err(DeletionSubjectError::InvalidId);
        }
        let subject = StreamSubject::new(format!("{}{id}", self.scope.as_prefix()))?;
        let current_position = subject_current_position(stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
