use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};
use trogon_team::RolePolicyStreamId;
use trogonai_proto::teams::TenantId;

use super::{RolePolicyStoreError, profile::validate_history};

#[derive(Clone, Debug)]
pub(super) struct RolePolicySubjects {
    pub tenant: TenantId,
    pub scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub enum RolePolicySubjectError {
    #[error("role-policy belongs to a different tenant")]
    WrongTenant,
    #[error("invalid role-policy event subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect role-policy history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("role-policy history no longer satisfies the required storage profile")]
    UnsafeHistory(#[source] Box<RolePolicyStoreError>),
    #[error("could not read the latest role-policy position")]
    Position(#[from] StreamStoreError),
}

impl RolePolicySubjects {
    fn subject(&self, id: &RolePolicyStreamId) -> Result<StreamSubject, RolePolicySubjectError> {
        let scope = id.scope();
        if scope.tenant_id != self.tenant.value {
            return Err(RolePolicySubjectError::WrongTenant);
        }
        let project = hex::encode(&scope.project_id);
        let team = hex::encode(&scope.team_id);
        let agent = hex::encode(scope.agent_id.as_str());
        let revision = scope.agent_revision.get();
        Ok(StreamSubject::new(format!(
            "{}{project}.{team}.{agent}.{revision}.events",
            self.scope.as_prefix()
        ))?)
    }
}

impl StreamSubjectResolver<RolePolicyStreamId> for RolePolicySubjects {
    type Error = RolePolicySubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &RolePolicyStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|error| RolePolicySubjectError::UnsafeHistory(Box::new(error)))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
