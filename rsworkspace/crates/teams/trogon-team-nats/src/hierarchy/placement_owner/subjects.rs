use async_nats::jetstream;
use trogon_agent_placement_domain::PlacementStreamId;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};
use trogon_team_service::TeamServiceError;

use crate::profile::isolated;
use trogon_decider_nats::require_protected_history;

/// Tenant-scoped subjects for one Agent placement history stream.
#[derive(Clone)]
pub(super) struct PlacementSubjects {
    pub(super) tenant: String,
    pub(super) scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum PlacementSubjectError {
    #[error("placement belongs to a different tenant")]
    WrongTenant,
    #[error("invalid placement event subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect placement history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("placement history no longer satisfies the required storage profile")]
    UnsafeHistory,
    #[error("could not read the latest placement position")]
    Position(#[from] StreamStoreError),
}

impl From<PlacementSubjectError> for TeamServiceError {
    fn from(error: PlacementSubjectError) -> Self {
        match error {
            PlacementSubjectError::WrongTenant => Self::Denied,
            PlacementSubjectError::Subject(_) => Self::InvalidInput,
            PlacementSubjectError::StreamInfo(_)
            | PlacementSubjectError::UnsafeHistory
            | PlacementSubjectError::Position(_) => Self::Unavailable,
        }
    }
}

impl PlacementSubjects {
    pub(super) fn subject(&self, id: &PlacementStreamId) -> Result<StreamSubject, PlacementSubjectError> {
        if id.tenant().as_str() != self.tenant {
            return Err(PlacementSubjectError::WrongTenant);
        }
        Ok(StreamSubject::new(format!(
            "{}{}",
            self.scope.as_prefix(),
            id.subject_token()
        ))?)
    }
}

impl StreamSubjectResolver<PlacementStreamId> for PlacementSubjects {
    type Error = PlacementSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events: &jetstream::stream::Stream,
        stream_id: &PlacementStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current = events.get_info().await?;
        if current.created != events.cached_info().created {
            return Err(PlacementSubjectError::UnsafeHistory);
        }
        require_protected_history(&current.config).map_err(|_| PlacementSubjectError::UnsafeHistory)?;
        if current.config.subjects != [self.scope.pattern()] || !isolated(&current.config) {
            return Err(PlacementSubjectError::UnsafeHistory);
        }
        let current_position = subject_current_position(events, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
