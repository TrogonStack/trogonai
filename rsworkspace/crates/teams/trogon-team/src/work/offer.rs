use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    Budget, CapabilityId, CorrelationId, EvidenceRef, OfferId, RoleId, WorkError, WorkEvent, WorkState, WorkStreamId,
    events::WorkOffered,
};

/// Publishes role-targeted anycast work. Retries with the same offer are idempotent.
#[derive(Debug, Clone)]
pub struct OfferWork {
    stream: WorkStreamId,
    offer_id: OfferId,
    role: RoleId,
    correlation: CorrelationId,
    evidence: EvidenceRef,
    required_capabilities: Vec<CapabilityId>,
    budget: Budget,
}

impl OfferWork {
    pub fn new(
        stream: WorkStreamId,
        offer_id: OfferId,
        role: RoleId,
        correlation: CorrelationId,
        evidence: EvidenceRef,
        required_capabilities: Vec<CapabilityId>,
        budget: Budget,
    ) -> Self {
        Self {
            stream,
            offer_id,
            role,
            correlation,
            evidence,
            required_capabilities,
            budget,
        }
    }

    pub fn offer_id(&self) -> &OfferId {
        &self.offer_id
    }

    pub fn role(&self) -> &RoleId {
        &self.role
    }
}

impl Decider for OfferWork {
    type StreamId = WorkStreamId;
    type State = WorkState;
    type Event = WorkEvent;
    type DecideError = WorkError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &WorkState, command: &Self) -> Result<Decision<Self>, WorkError> {
        if !matches!(state.phase(), super::WorkPhase::Missing) {
            return Err(state.matching_offer(
                &command.offer_id,
                &command.role,
                &command.correlation,
                &command.evidence,
                &command.required_capabilities,
                command.budget,
            ));
        }
        Ok(Decision::event(WorkEvent::Offered(WorkOffered {
            scope: command.stream.scope().clone(),
            revision: 1,
            offer_id: command.offer_id.clone(),
            role: command.role.clone(),
            correlation: command.correlation.clone(),
            evidence: command.evidence.clone(),
            required_capabilities: command.required_capabilities.clone(),
            budget: command.budget,
        })))
    }
}
