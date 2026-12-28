use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError, SubjectState,
    subject_current_position,
};
use trogon_peer::PeerId;

use crate::PeerTenant;

use super::PeerStoreError;
use super::profile::validate_history;

#[derive(Debug, thiserror::Error)]
pub enum PeerSubjectError {
    #[error("peer event scope is invalid: {0}")]
    Scope(#[from] SubjectScopeError),
    #[error("peer event subject is invalid: {0}")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect peer event history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("peer event history no longer satisfies the required storage profile")]
    UnsafeHistory(#[source] Box<PeerStoreError>),
    #[error("peer event position lookup failed: {0}")]
    Position(#[from] StreamStoreError),
}

#[derive(Debug, Clone)]
pub struct PeerSubjectResolver {
    tenant: PeerTenant,
    scope: SubjectScope,
}

impl PeerSubjectResolver {
    pub fn new(tenant: PeerTenant) -> Result<Self, PeerSubjectError> {
        let scope = SubjectScope::new(format!("{}.peer.v1.peer", tenant.as_str()))?;
        Ok(Self { tenant, scope })
    }

    pub fn tenant(&self) -> &PeerTenant {
        &self.tenant
    }

    pub fn subject(&self, peer_id: &PeerId) -> Result<StreamSubject, PeerSubjectError> {
        StreamSubject::new(format!("{}.peer.v1.peer.{peer_id}.events", self.tenant.as_str()))
            .map_err(PeerSubjectError::Subject)
    }

    pub(crate) fn peer_from_subject(&self, subject: &str) -> Result<PeerId, PeerEnrolledSubjectError> {
        let prefix = self.scope.as_prefix();
        let rest = subject.strip_prefix(prefix).ok_or(PeerEnrolledSubjectError)?;
        let peer = rest.strip_suffix(".events").ok_or(PeerEnrolledSubjectError)?;
        if peer.contains('.') || peer.is_empty() {
            return Err(PeerEnrolledSubjectError);
        }
        PeerId::parse(peer).map_err(|_| PeerEnrolledSubjectError)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerEnrolledSubjectError;

impl StreamSubjectResolver<PeerId> for PeerSubjectResolver {
    type Error = PeerSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &PeerId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        // A stream can be reconfigured after this store was opened.
        let current = events_stream.get_info().await?;
        validate_history(&events_stream.cached_info().config, &current.config)
            .map_err(|error| PeerSubjectError::UnsafeHistory(Box::new(error)))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
