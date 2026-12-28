use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};

use super::RouteError;
use super::stream_id::RouteStreamId;
use crate::profile::validate_history;

#[derive(Clone, Debug)]
pub(crate) struct RouteSubjects {
    pub scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RouteSubjectError {
    #[error("invalid team route subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect team route history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("team route history no longer satisfies the required storage profile")]
    UnsafeHistory,
    #[error("could not read the latest team route position")]
    Position(#[from] StreamStoreError),
}

impl From<RouteSubjectError> for RouteError {
    fn from(_: RouteSubjectError) -> Self {
        RouteError::Unavailable
    }
}

impl RouteSubjects {
    pub(crate) fn subject(&self, id: &RouteStreamId) -> Result<StreamSubject, RouteSubjectError> {
        Ok(StreamSubject::new(format!(
            "{}{}.{}.events",
            self.scope.as_prefix(),
            hex::encode(id.project.as_bytes()),
            hex::encode(id.team.as_bytes()),
        ))?)
    }
}

impl StreamSubjectResolver<RouteStreamId> for RouteSubjects {
    type Error = RouteSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &RouteStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|_| RouteSubjectError::UnsafeHistory)?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
