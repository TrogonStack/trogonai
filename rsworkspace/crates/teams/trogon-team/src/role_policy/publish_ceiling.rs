use std::collections::BTreeSet;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    PolicyIssuerId, RolePolicyError, RolePolicyEvent, RolePolicyPhase, RolePolicyState, RolePolicyStreamId,
    domain::require_future, domain::require_non_empty_roles, events::RoleCeilingPublished,
};
use crate::{Budget, CapabilityId, RoleId, UnixMillis};

/// Inputs for [`PublishRoleCeiling`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct PublishRoleCeilingParams {
    pub stream: RolePolicyStreamId,
    pub issuer: PolicyIssuerId,
    pub roles: BTreeSet<RoleId>,
    pub capabilities: BTreeSet<CapabilityId>,
    pub claim_capacity: Budget,
    pub now: UnixMillis,
    pub expires_at: UnixMillis,
}

/// Publishes the first independent role-delegation ceiling for one Agent revision.
#[derive(Debug, Clone)]
pub struct PublishRoleCeiling {
    params: PublishRoleCeilingParams,
}

impl PublishRoleCeiling {
    pub fn new(params: PublishRoleCeilingParams) -> Self {
        Self { params }
    }

    pub fn stream(&self) -> &RolePolicyStreamId {
        &self.params.stream
    }

    pub fn issuer(&self) -> &PolicyIssuerId {
        &self.params.issuer
    }
}

impl Decider for PublishRoleCeiling {
    type StreamId = RolePolicyStreamId;
    type State = RolePolicyState;
    type Event = RolePolicyEvent;
    type DecideError = RolePolicyError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.params.stream
    }

    fn decide(state: &RolePolicyState, command: &Self) -> Result<Decision<Self>, RolePolicyError> {
        let params = &command.params;
        require_non_empty_roles(&params.roles)?;
        if params.capabilities.iter().any(|key| key.as_str().trim().is_empty()) {
            return Err(RolePolicyError::InvalidId);
        }
        require_future(params.now, params.expires_at)?;
        match state.phase() {
            RolePolicyPhase::Missing => {}
            RolePolicyPhase::CeilingRevoked { .. } => return Err(RolePolicyError::CeilingRevoked),
            RolePolicyPhase::Bound { .. } => return Err(RolePolicyError::AlreadyBound),
        }
        Ok(Decision::event(RolePolicyEvent::CeilingPublished(
            RoleCeilingPublished {
                scope: params.stream.scope().clone(),
                revision: 1,
                issuer: params.issuer.clone(),
                roles: params.roles.clone(),
                capabilities: params.capabilities.clone(),
                claim_capacity: params.claim_capacity,
                expires_at: params.expires_at,
                decided_at: params.now,
            },
        )))
    }
}
