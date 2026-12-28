use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};

use super::ControlError;
use super::stream_id::ControlStreamId;
use crate::profile::validate_history;

#[derive(Clone, Debug)]
pub(crate) struct ControlSubjects {
    pub scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ControlSubjectError {
    #[error("invalid handoff control subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect handoff control history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("handoff control history no longer satisfies the required storage profile")]
    UnsafeHistory,
    #[error("could not read the latest handoff control position")]
    Position(#[from] StreamStoreError),
}

impl From<ControlSubjectError> for ControlError {
    fn from(_: ControlSubjectError) -> Self {
        ControlError::Unavailable
    }
}

impl ControlSubjects {
    pub(crate) fn subject(&self, id: &ControlStreamId) -> Result<StreamSubject, ControlSubjectError> {
        Ok(StreamSubject::new(format!(
            "{}{}.{}.{}.events",
            self.scope.as_prefix(),
            hex::encode(id.project.as_bytes()),
            hex::encode(id.team.as_bytes()),
            hex::encode(id.handoff.as_bytes()),
        ))?)
    }
}

impl StreamSubjectResolver<ControlStreamId> for ControlSubjects {
    type Error = ControlSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &ControlStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|_| ControlSubjectError::UnsafeHistory)?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
