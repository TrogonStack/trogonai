use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};

use super::PendingRoleError;
use super::stream_id::PendingRoleStreamId;
use super::types::PendingRoleKey;
use crate::profile::validate_history;

#[derive(Clone)]
pub(crate) struct PendingRoleSubjects {
    pub scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PendingRoleSubjectError {
    #[error("invalid pending role subject")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect pending role history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("pending role history no longer satisfies the required storage profile")]
    UnsafeHistory,
    #[error("could not read the latest pending role position")]
    Position(#[from] StreamStoreError),
}

impl From<PendingRoleSubjectError> for PendingRoleError {
    fn from(_: PendingRoleSubjectError) -> Self {
        PendingRoleError::Unavailable
    }
}

impl PendingRoleSubjects {
    pub(crate) fn subject(&self, id: &PendingRoleStreamId) -> Result<StreamSubject, PendingRoleSubjectError> {
        Ok(StreamSubject::new(format!(
            "{}{}.{}.{}.{}.events",
            self.scope.as_prefix(),
            hex::encode(id.key.project_id.as_bytes()),
            hex::encode(id.key.team_id.as_bytes()),
            hex::encode(id.key.sender_peer_id.as_bytes()),
            hex::encode(id.key.request_id.as_bytes()),
        ))?)
    }

    /// Project-scoped subject filter for pending-role histories under one project.
    pub(crate) fn project_filter(&self, project: &str) -> String {
        format!(
            "{}{}.*.*.*.events",
            self.scope.as_prefix(),
            hex::encode(project.as_bytes())
        )
    }

    /// Parses a key from a subject already constrained to `project`.
    pub(crate) fn key_from_subject(&self, subject: &str, project: &str) -> Result<PendingRoleKey, ()> {
        let rest = subject.strip_prefix(self.scope.as_prefix()).ok_or(())?;
        let rest = rest.strip_suffix(".events").ok_or(())?;
        let mut parts = rest.split('.');
        let project_hex = parts.next().ok_or(())?;
        let team_hex = parts.next().ok_or(())?;
        let sender_hex = parts.next().ok_or(())?;
        let request_hex = parts.next().ok_or(())?;
        if parts.next().is_some() || project_hex != hex::encode(project.as_bytes()) {
            return Err(());
        }
        let key = PendingRoleKey {
            project_id: decode_token(project_hex)?,
            team_id: decode_token(team_hex)?,
            sender_peer_id: decode_token(sender_hex)?,
            request_id: decode_token(request_hex)?,
        };
        key.validate().map_err(|_| ())?;
        if key.project_id != project {
            return Err(());
        }
        Ok(key)
    }
}

fn decode_token(hex_token: &str) -> Result<String, ()> {
    if hex_token.is_empty() {
        return Err(());
    }
    let bytes = hex::decode(hex_token).map_err(|_| ())?;
    let value = String::from_utf8(bytes).map_err(|_| ())?;
    if hex::encode(value.as_bytes()) != hex_token {
        return Err(());
    }
    Ok(value)
}

impl StreamSubjectResolver<PendingRoleStreamId> for PendingRoleSubjects {
    type Error = PendingRoleSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &PendingRoleStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|_| PendingRoleSubjectError::UnsafeHistory)?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
