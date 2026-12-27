use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};
use trogon_team::TeamStreamId;
use trogonai_proto::teams::TenantId;

use crate::{TeamStoreError, profile::validate_history};

#[derive(Clone, Debug)]
pub(crate) struct TeamSubjects {
    pub tenant: TenantId,
    pub scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub enum TeamSubjectError {
    #[error("team belongs to a different tenant")]
    WrongTenant,
    #[error("missing team identifier")]
    MissingTeamId,
    #[error("invalid membership event subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect membership history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("membership history no longer satisfies the required storage profile")]
    UnsafeHistory(#[source] Box<TeamStoreError>),
    #[error("could not read the latest membership position")]
    Position(#[from] StreamStoreError),
}

impl TeamSubjects {
    fn subject(&self, id: &TeamStreamId) -> Result<StreamSubject, TeamSubjectError> {
        let scope = id.scope();
        if scope.tenant_id.as_option() != Some(&self.tenant) {
            return Err(TeamSubjectError::WrongTenant);
        }
        // Opaque IDs may contain dots, whitespace and NATS wildcards. Each must remain exactly one token.
        let project = hex::encode(&scope.project_id.value);
        let team = hex::encode(scope.team_id.value.as_deref().ok_or(TeamSubjectError::MissingTeamId)?);
        Ok(StreamSubject::new(format!(
            "{}{project}.{team}.events",
            self.scope.as_prefix()
        ))?)
    }
}

impl StreamSubjectResolver<TeamStreamId> for TeamSubjects {
    type Error = TeamSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &TeamStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        // A stream can be reconfigured after this store was opened.
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|error| TeamSubjectError::UnsafeHistory(Box::new(error)))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[cfg(test)]
mod tests;
