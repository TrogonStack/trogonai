use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};
use trogon_team::{ChannelRecoveryId, ChannelScope, ChannelStreamId};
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
    async fn resolve(
        &self,
        events_stream: &jetstream::stream::Stream,
        scope: &ChannelScope,
        project_token: String,
    ) -> Result<SubjectState, ChannelSubjectError> {
        if scope.tenant_id != self.tenant.value {
            return Err(ChannelSubjectError::WrongTenant);
        }
        let subject = StreamSubject::new(format!(
            "{}{project_token}.{}.{}.events",
            self.scope.as_prefix(),
            hex::encode(&scope.team_id),
            hex::encode(&scope.channel_id),
        ))?;
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|error| ChannelSubjectError::UnsafeHistory(Box::new(error)))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }

    /// Team-scoped subject filter for channel histories under one project/team.
    pub(crate) fn team_filter(&self, project: &str, team: &str) -> String {
        format!(
            "{}{}.{}.*.events",
            self.scope.as_prefix(),
            hex::encode(project),
            hex::encode(team)
        )
    }

    /// Parses a channel ID from a subject already constrained to `project`/`team`.
    pub(crate) fn channel_from_subject(
        &self,
        subject: &str,
        project: &str,
        team: &str,
    ) -> Result<String, ChannelListSubjectError> {
        let rest = subject
            .strip_prefix(self.scope.as_prefix())
            .ok_or(ChannelListSubjectError)?;
        let rest = rest.strip_suffix(".events").ok_or(ChannelListSubjectError)?;
        let mut parts = rest.split('.');
        let project_hex = parts.next().ok_or(ChannelListSubjectError)?;
        let team_hex = parts.next().ok_or(ChannelListSubjectError)?;
        let channel_hex = parts.next().ok_or(ChannelListSubjectError)?;
        if parts.next().is_some()
            || project_hex != hex::encode(project)
            || team_hex != hex::encode(team)
            || channel_hex.is_empty()
        {
            return Err(ChannelListSubjectError);
        }
        let bytes = hex::decode(channel_hex).map_err(|_| ChannelListSubjectError)?;
        let channel = String::from_utf8(bytes).map_err(|_| ChannelListSubjectError)?;
        if hex::encode(&channel) != channel_hex {
            return Err(ChannelListSubjectError);
        }
        ChannelScope::new(&self.tenant.value, project, team, channel)
            .map(|scope| scope.channel_id)
            .map_err(|_| ChannelListSubjectError)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChannelListSubjectError;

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
        let scope = stream_id.scope();
        self.resolve(events_stream, scope, hex::encode(&scope.project_id)).await
    }
}

impl StreamSubjectResolver<ChannelRecoveryId> for ChannelSubjects {
    type Error = ChannelSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &ChannelRecoveryId,
    ) -> Result<SubjectState, Self::Error> {
        let scope = stream_id.channel().scope();
        // The prefix cannot occur in an ordinary hex project token, so the
        // recovery subject never creates an extra channel in team discovery.
        self.resolve(events_stream, scope, format!("r{}", hex::encode(&scope.project_id)))
            .await
    }
}
