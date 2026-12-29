use async_nats::jetstream;
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};
use trogon_team::tool_permission::ToolPermissionStreamId;
use trogon_team_service::TeamServiceError;

use crate::profile::validate_history;

#[derive(Clone, Debug)]
pub(crate) struct ToolPermissionSubjects {
    pub tenant: String,
    pub scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ToolPermissionSubjectError {
    #[error("tool permission belongs to a different tenant")]
    WrongTenant,
    #[error("invalid tool permission event subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect tool permission history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("tool permission history no longer satisfies the required storage profile")]
    UnsafeHistory,
    #[error("could not read the latest tool permission position")]
    Position(#[from] StreamStoreError),
}

impl From<ToolPermissionSubjectError> for TeamServiceError {
    fn from(error: ToolPermissionSubjectError) -> Self {
        match error {
            ToolPermissionSubjectError::WrongTenant => TeamServiceError::Denied,
            ToolPermissionSubjectError::Subject(_) => TeamServiceError::InvalidInput,
            ToolPermissionSubjectError::StreamInfo(_)
            | ToolPermissionSubjectError::UnsafeHistory
            | ToolPermissionSubjectError::Position(_) => TeamServiceError::Unavailable,
        }
    }
}

impl ToolPermissionSubjects {
    /// Subject tokens are project/team plus a fixed digest of the stream key.
    /// Opaque Session and argument material never appear on the wire subject.
    pub(crate) fn subject(&self, id: &ToolPermissionStreamId) -> Result<StreamSubject, ToolPermissionSubjectError> {
        let scope = id.scope();
        if scope.tenant_id != self.tenant {
            return Err(ToolPermissionSubjectError::WrongTenant);
        }
        let digest = hex::encode(Sha256::digest(id.as_ref().as_bytes()));
        Ok(StreamSubject::new(format!(
            "{}{}.{}.{}.events",
            self.scope.as_prefix(),
            hex::encode(scope.project_id.as_bytes()),
            hex::encode(scope.team_id.as_bytes()),
            digest,
        ))?)
    }
}

impl StreamSubjectResolver<ToolPermissionStreamId> for ToolPermissionSubjects {
    type Error = ToolPermissionSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &ToolPermissionStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|_| ToolPermissionSubjectError::UnsafeHistory)?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
