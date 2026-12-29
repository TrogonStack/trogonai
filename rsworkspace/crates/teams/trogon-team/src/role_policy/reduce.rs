use std::collections::BTreeSet;
use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    OperatorId, OperatorRoleGrant, RolePolicyError, RolePolicyEvent, RolePolicyPhase, RolePolicyState,
    RolePolicyStreamId,
    domain::{is_reduction, require_distinct, require_future, require_non_empty_roles, within_ceiling},
    events::OperatorRoleReduced,
};
use crate::{Budget, CapabilityId, RoleId, UnixMillis};

/// Inputs for [`ReduceOperatorRole`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct ReduceOperatorRoleParams {
    pub stream: RolePolicyStreamId,
    pub expected_revision: NonZeroU64,
    pub operator: OperatorId,
    pub roles: BTreeSet<RoleId>,
    pub capabilities: BTreeSet<CapabilityId>,
    pub claim_capacity: Budget,
    pub now: UnixMillis,
    pub expires_at: UnixMillis,
}

/// Shrinks a live operator grant without elevating past the grant or ceiling.
#[derive(Debug, Clone)]
pub struct ReduceOperatorRole {
    params: ReduceOperatorRoleParams,
}

impl ReduceOperatorRole {
    pub fn new(params: ReduceOperatorRoleParams) -> Self {
        Self { params }
    }

    pub fn stream(&self) -> &RolePolicyStreamId {
        &self.params.stream
    }

    pub fn operator(&self) -> &OperatorId {
        &self.params.operator
    }
}

impl Decider for ReduceOperatorRole {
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
        require_future(params.now, params.expires_at)?;
        let revision = state.next_grant_mutation_revision(&params.stream, params.expected_revision)?;
        let RolePolicyPhase::Bound { ceiling, grant } = state.phase() else {
            return match state.phase() {
                RolePolicyPhase::CeilingRevoked { .. } => Err(RolePolicyError::CeilingRevoked),
                _ => Err(RolePolicyError::MissingCeiling),
            };
        };
        let Some(prior) = grant else {
            return Err(RolePolicyError::MissingGrant);
        };
        if params.operator != prior.operator {
            return Err(RolePolicyError::IdentityConflict);
        }
        require_distinct(&ceiling.issuer, &params.operator)?;
        within_ceiling(
            ceiling,
            &params.roles,
            &params.capabilities,
            params.claim_capacity,
            params.expires_at,
        )?;
        if ceiling.expires_at <= params.now {
            return Err(RolePolicyError::InvalidExpiry);
        }
        let next = OperatorRoleGrant {
            operator: params.operator.clone(),
            roles: params.roles.clone(),
            capabilities: params.capabilities.clone(),
            claim_capacity: params.claim_capacity,
            expires_at: params.expires_at,
        };
        if !is_reduction(prior, &next) {
            return Err(RolePolicyError::Elevation);
        }
        Ok(Decision::event(RolePolicyEvent::RoleReduced(OperatorRoleReduced {
            scope: params.stream.scope().clone(),
            revision,
            issuer: ceiling.issuer.clone(),
            operator: params.operator.clone(),
            roles: params.roles.clone(),
            capabilities: params.capabilities.clone(),
            claim_capacity: params.claim_capacity,
            expires_at: params.expires_at,
            decided_at: params.now,
        })))
    }
}
