use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};
use trogon_team::ChannelStreamId;
use trogonai_proto::teams::TenantId;

use super::ChannelStoreError;
use super::profile::validate_history;

#[derive(Clone, Debug)]
pub(crate) struct ChannelSubjects {
    pub tenant: TenantId,
    pub scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub enum ChannelSubjectError {
    #[error("channel belongs to a different tenant")]
    WrongTenant,
    #[error("invalid channel event subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect channel history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("channel history no longer satisfies the required storage profile")]
    UnsafeHistory(#[source] Box<ChannelStoreError>),
    #[error("could not read the latest channel position")]
    Position(#[from] StreamStoreError),
}

impl ChannelSubjects {
    fn subject(&self, id: &ChannelStreamId) -> Result<StreamSubject, ChannelSubjectError> {
        let scope = id.scope();
        if scope.tenant_id.as_str() != self.tenant.value.as_str() {
            return Err(ChannelSubjectError::WrongTenant);
        }
        let project = hex::encode(&scope.project_id);
        let team = hex::encode(&scope.team_id);
        let channel = hex::encode(&scope.channel_id);
        Ok(StreamSubject::new(format!(
            "{}{project}.{team}.{channel}.events",
            self.scope.as_prefix()
        ))?)
    }
}

impl StreamSubjectResolver<ChannelStreamId> for ChannelSubjects {
    type Error = ChannelSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &ChannelStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|error| ChannelSubjectError::UnsafeHistory(Box::new(error)))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
