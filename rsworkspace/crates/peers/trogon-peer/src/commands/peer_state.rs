use trogonai_proto::peers::state_v1alpha1;

use super::{EnrollmentFacts, EvolveError, state_values};

/// Only replay and checked snapshot restoration can populate a peer.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerState {
    pub(super) payload: state_v1alpha1::PeerState,
    pub(super) facts: Option<EnrollmentFacts>,
}

impl Default for PeerState {
    fn default() -> Self {
        Self {
            payload: state_v1alpha1::PeerState {
                next_intake_ordinal: Some(1),
                ..Default::default()
            },
            facts: None,
        }
    }
}

impl std::ops::Deref for PeerState {
    type Target = state_v1alpha1::PeerState;

    fn deref(&self) -> &Self::Target {
        &self.payload
    }
}

impl TryFrom<state_v1alpha1::PeerState> for PeerState {
    type Error = EvolveError;

    fn try_from(payload: state_v1alpha1::PeerState) -> Result<Self, Self::Error> {
        let facts = payload
            .enrollment
            .as_option()
            .map(state_values::parse_enrollment_facts)
            .transpose()?;
        if let Some(attachment) = payload.attachment.as_option() {
            let enrollment = payload.enrollment.as_option().ok_or(EvolveError::MissingEnrollment)?;
            state_values::validate_attachment(enrollment, attachment)?;
            let availability = payload
                .availability
                .and_then(|value| value.as_known())
                .ok_or(EvolveError::InvalidObservation)?;
            let condition = payload
                .condition
                .map(|value| value.as_known().ok_or(EvolveError::InvalidObservation))
                .transpose()?;
            let active_at = payload
                .active_at
                .as_option()
                .map(|at| state_values::read_time(Some(at), "active_at"))
                .transpose()?;
            super::domain::PeerObservation::new(availability, condition, active_at)
                .map_err(EvolveError::InvalidObservationValue)?;
            if active_at.is_some_and(|at| state_values::compare_time(&attachment.observed_at, at).is_lt()) {
                return Err(EvolveError::InvalidObservation);
            }
        } else if payload.availability.is_some()
            || payload.condition.is_some()
            || payload.active_at.is_set()
            || !payload.outbox.is_empty()
            || !payload.batches.is_empty()
        {
            return Err(EvolveError::InvalidAttachment);
        }
        super::mailbox_snapshot::validate(&payload)?;
        Ok(Self { payload, facts })
    }
}

impl From<PeerState> for state_v1alpha1::PeerState {
    fn from(value: PeerState) -> Self {
        value.payload
    }
}

impl AsRef<state_v1alpha1::PeerState> for PeerState {
    fn as_ref(&self) -> &state_v1alpha1::PeerState {
        &self.payload
    }
}

impl trogon_decider::StateSnapshot for PeerState {
    type Payload = state_v1alpha1::PeerState;
}
