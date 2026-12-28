use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};
use trogon_team::WorkStreamId;
use trogonai_proto::teams::TenantId;

use super::{WorkStoreError, profile::validate_history};

#[derive(Clone, Debug)]
pub(super) struct WorkSubjects {
    pub tenant: TenantId,
    pub scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub enum WorkSubjectError {
    #[error("work belongs to a different tenant")]
    WrongTenant,
    #[error("invalid work event subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect work history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("work history no longer satisfies the required storage profile")]
    UnsafeHistory(#[source] Box<WorkStoreError>),
    #[error("could not read the latest work position")]
    Position(#[from] StreamStoreError),
}

impl WorkSubjects {
    fn subject(&self, id: &WorkStreamId) -> Result<StreamSubject, WorkSubjectError> {
        let scope = id.scope();
        if scope.tenant_id != self.tenant.value {
            return Err(WorkSubjectError::WrongTenant);
        }
        let project = hex::encode(&scope.project_id);
        let team = hex::encode(&scope.team_id);
        let task = hex::encode(scope.task_id.as_str());
        Ok(StreamSubject::new(format!(
            "{}{project}.{team}.{task}.events",
            self.scope.as_prefix()
        ))?)
    }
}

impl StreamSubjectResolver<WorkStreamId> for WorkSubjects {
    type Error = WorkSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &WorkStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|error| WorkSubjectError::UnsafeHistory(Box::new(error)))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
