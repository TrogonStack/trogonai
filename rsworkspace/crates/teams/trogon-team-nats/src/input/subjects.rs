use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};
use trogon_team::input::InputStreamId;
use trogon_team_service::TeamServiceError;

use crate::profile::validate_history;

#[derive(Clone, Debug)]
pub(crate) struct InputSubjects {
    pub tenant: String,
    pub scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum InputSubjectError {
    #[error("input belongs to a different tenant")]
    WrongTenant,
    #[error("invalid input event subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect input history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("input history no longer satisfies the required storage profile")]
    UnsafeHistory,
    #[error("could not read the latest input position")]
    Position(#[from] StreamStoreError),
}

impl From<InputSubjectError> for TeamServiceError {
    fn from(error: InputSubjectError) -> Self {
        match error {
            InputSubjectError::WrongTenant => TeamServiceError::Denied,
            InputSubjectError::Subject(_) => TeamServiceError::InvalidInput,
            InputSubjectError::StreamInfo(_) | InputSubjectError::UnsafeHistory | InputSubjectError::Position(_) => {
                TeamServiceError::Unavailable
            }
        }
    }
}

impl InputSubjects {
    /// Subject tokens are project/team/handoff only. The opaque handoff token is
    /// the host-derived request ID; managed Session IDs never appear here.
    pub(crate) fn subject(&self, id: &InputStreamId) -> Result<StreamSubject, InputSubjectError> {
        let scope = id.scope();
        if scope.tenant_id != self.tenant {
            return Err(InputSubjectError::WrongTenant);
        }
        Ok(StreamSubject::new(format!(
            "{}{}.{}.{}.events",
            self.scope.as_prefix(),
            hex::encode(scope.project_id.as_bytes()),
            hex::encode(scope.team_id.as_bytes()),
            hex::encode(scope.request_id.as_str().as_bytes()),
        ))?)
    }
}

impl StreamSubjectResolver<InputStreamId> for InputSubjects {
    type Error = InputSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &InputStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|_| InputSubjectError::UnsafeHistory)?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
