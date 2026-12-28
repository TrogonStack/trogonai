use trogonai_proto::peers::{
    state_v1alpha1,
    v1alpha1::{PeerBatch, PeerBatchRetired, PeerCondition},
};

#[repr(transparent)]
#[derive(Debug, Clone, PartialEq)]
pub struct PeerState(state_v1alpha1::PeerState);

impl PeerState {
    /// A connector-reported wait on this attachment. Check its lease separately.
    pub fn awaiting_human(&self) -> bool {
        matches!(
            self.condition.and_then(|value| value.as_known()),
            Some(PeerCondition::PEER_CONDITION_APPROVAL | PeerCondition::PEER_CONDITION_INPUT)
        )
    }

    /// Durable automatic-turn admissions for `message_id` across lease generations.
    pub fn turn_attempts(&self, message_id: &str) -> u32 {
        self.turn_reservations
            .iter()
            .filter(|reservation| reservation.message_id.as_deref() == Some(message_id))
            .count()
            .try_into()
            .unwrap_or(u32::MAX)
    }

    /// Unacknowledged prepared work that has not been administratively retired.
    pub fn batch_pending(&self, batch: &PeerBatch) -> bool {
        !batch.acknowledged_at.is_set()
            && !self.retirements.iter().any(|retirement| {
                (batch.batch_id.is_some() && retirement.batch_id == batch.batch_id)
                    || batch
                        .message_ids
                        .iter()
                        .any(|message_id| retirement.message_id.as_ref() == Some(message_id))
            })
    }

    pub(super) fn replies_to_retired(&self, key: &str, parent: Option<&str>) -> bool {
        parent.is_some_and(|id| self.retirement(id).is_some())
            || key
                .strip_prefix("managed-reply-")
                .is_some_and(|id| self.retirement(id).is_some())
    }

    /// Audited retirement recorded for `message_id`, if any.
    pub fn retirement(&self, message_id: &str) -> Option<&PeerBatchRetired> {
        self.retirements
            .iter()
            .find(|retirement| retirement.message_id.as_deref() == Some(message_id))
    }
}

impl Default for PeerState {
    fn default() -> Self {
        Self(state_v1alpha1::PeerState {
            next_intake_ordinal: Some(1),
            ..Default::default()
        })
    }
}

impl std::ops::Deref for PeerState {
    type Target = state_v1alpha1::PeerState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for PeerState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl From<state_v1alpha1::PeerState> for PeerState {
    fn from(value: state_v1alpha1::PeerState) -> Self {
        Self(value)
    }
}

impl From<PeerState> for state_v1alpha1::PeerState {
    fn from(value: PeerState) -> Self {
        value.0
    }
}

impl AsRef<state_v1alpha1::PeerState> for PeerState {
    fn as_ref(&self) -> &state_v1alpha1::PeerState {
        &self.0
    }
}

impl trogon_decider::StateSnapshot for PeerState {
    type Payload = state_v1alpha1::PeerState;
}
