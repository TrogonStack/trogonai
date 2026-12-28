use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};
use trogon_team::WorkflowStreamId;
use trogonai_proto::teams::TenantId;

use super::{WorkflowStoreError, profile::validate_history};

#[derive(Clone, Debug)]
pub(super) struct WorkflowSubjects {
    pub tenant: TenantId,
    pub scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub enum WorkflowSubjectError {
    #[error("workflow belongs to a different tenant")]
    WrongTenant,
    #[error("invalid workflow event subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect workflow history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("workflow history no longer satisfies the required storage profile")]
    UnsafeHistory(#[source] Box<WorkflowStoreError>),
    #[error("could not read the latest workflow position")]
    Position(#[from] StreamStoreError),
}

impl WorkflowSubjects {
    fn subject(&self, id: &WorkflowStreamId) -> Result<StreamSubject, WorkflowSubjectError> {
        let scope = id.scope();
        if scope.tenant_id != self.tenant.value {
            return Err(WorkflowSubjectError::WrongTenant);
        }
        let project = hex::encode(&scope.project_id);
        let team = hex::encode(&scope.team_id);
        let job = hex::encode(scope.job_id.as_str());
        Ok(StreamSubject::new(format!(
            "{}{project}.{team}.{job}.events",
            self.scope.as_prefix()
        ))?)
    }
}

impl StreamSubjectResolver<WorkflowStreamId> for WorkflowSubjects {
    type Error = WorkflowSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &WorkflowStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|error| WorkflowSubjectError::UnsafeHistory(Box::new(error)))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
