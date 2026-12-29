use std::ops::Deref;
use trogon_peer::{
    AcceptedMessage, CollaborationRef, EnrollmentFacts, IdempotencyKey, IntakenMessage, PeerHistory, PeerId, PeerState,
    TrustedPeerOwner,
};

pub(crate) struct ScopedPeerHistory {
    history: PeerHistory,
    enrollment: EnrollmentFacts,
}

impl ScopedPeerHistory {
    pub(crate) fn from_history(history: PeerHistory, owner: &TrustedPeerOwner, peer: &PeerId) -> Option<Self> {
        let enrollment = history.enrollment()?.clone();
        if enrollment.identity().peer_id() != peer || enrollment.identity().owner().tenant() != owner.tenant() {
            return None;
        }
        Some(Self { history, enrollment })
    }

    pub(crate) fn collaboration(&self) -> &CollaborationRef {
        self.enrollment.collaboration()
    }

    pub(crate) fn inbox_entries(&self) -> std::slice::Iter<'_, IntakenMessage> {
        self.history.inbox()
    }

    pub(crate) fn accepted(&self, key: &IdempotencyKey) -> Option<&AcceptedMessage> {
        self.history.accepted(key)
    }

    pub(crate) fn require_capacity<E>(&self) -> Result<(), crate::HistoryError<E>> {
        if self.history.event_count() >= crate::MAX_HISTORY_EVENTS {
            return Err(crate::HistoryError::Limit);
        }
        Ok(())
    }
}

impl Deref for ScopedPeerHistory {
    type Target = PeerState;

    fn deref(&self) -> &Self::Target {
        self.history.state()
    }
}
