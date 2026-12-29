use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    PolicyIssuerId, RolePolicyActor, RolePolicyError, RolePolicyEvent, RolePolicyPhase, RolePolicyState,
    RolePolicyStreamId, domain::require_distinct, events::OperatorRoleRevoked, events::RoleCeilingRevoked,
};
use crate::UnixMillis;

/// Inputs for [`RevokeOperatorRole`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct RevokeOperatorRoleParams {
    pub stream: RolePolicyStreamId,
    pub expected_revision: NonZeroU64,
    pub actor: RolePolicyActor,
    pub now: UnixMillis,
}

/// Revokes the live operator grant at an exact revision.
#[derive(Debug, Clone)]
pub struct RevokeOperatorRole {
    params: RevokeOperatorRoleParams,
}

impl RevokeOperatorRole {
    pub fn new(params: RevokeOperatorRoleParams) -> Self {
        Self { params }
    }

    pub fn stream(&self) -> &RolePolicyStreamId {
        &self.params.stream
    }

    pub fn actor(&self) -> &RolePolicyActor {
        &self.params.actor
    }
}

impl Decider for RevokeOperatorRole {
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
        let revision = state.next_grant_revoke_revision(&params.stream, params.expected_revision)?;
        let RolePolicyPhase::Bound { ceiling, grant } = state.phase() else {
            return match state.phase() {
                RolePolicyPhase::CeilingRevoked { .. } => Err(RolePolicyError::CeilingRevoked),
                _ => Err(RolePolicyError::MissingCeiling),
            };
        };
        let Some(prior) = grant else {
            return Err(RolePolicyError::MissingGrant);
        };
        match &params.actor {
            RolePolicyActor::Issuer(issuer) if issuer == &ceiling.issuer => {}
            RolePolicyActor::Issuer(_) => return Err(RolePolicyError::WrongIssuer),
            RolePolicyActor::Operator(operator) => {
                require_distinct(&ceiling.issuer, operator)?;
                if operator != &prior.operator {
                    return Err(RolePolicyError::IdentityConflict);
                }
            }
        }
        Ok(Decision::event(RolePolicyEvent::RoleRevoked(OperatorRoleRevoked {
            scope: params.stream.scope().clone(),
            revision,
            issuer: ceiling.issuer.clone(),
            operator: prior.operator.clone(),
            actor: params.actor.clone(),
            decided_at: params.now,
        })))
    }
}

/// Inputs for [`RevokeRoleCeiling`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct RevokeRoleCeilingParams {
    pub stream: RolePolicyStreamId,
    pub expected_revision: NonZeroU64,
    pub issuer: PolicyIssuerId,
    pub now: UnixMillis,
}

/// Revokes the published ceiling so stale grant revisions cannot restore access.
#[derive(Debug, Clone)]
pub struct RevokeRoleCeiling {
    params: RevokeRoleCeilingParams,
}

impl RevokeRoleCeiling {
    pub fn new(params: RevokeRoleCeilingParams) -> Self {
        Self { params }
    }

    pub fn stream(&self) -> &RolePolicyStreamId {
        &self.params.stream
    }

    pub fn issuer(&self) -> &PolicyIssuerId {
        &self.params.issuer
    }
}

impl Decider for RevokeRoleCeiling {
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
        let revision = state.next_ceiling_revoke_revision(&params.stream, params.expected_revision)?;
        let RolePolicyPhase::Bound { ceiling, .. } = state.phase() else {
            return match state.phase() {
                RolePolicyPhase::CeilingRevoked { .. } => Err(RolePolicyError::CeilingRevoked),
                _ => Err(RolePolicyError::MissingCeiling),
            };
        };
        if params.issuer != ceiling.issuer {
            return Err(RolePolicyError::WrongIssuer);
        }
        Ok(Decision::event(RolePolicyEvent::CeilingRevoked(RoleCeilingRevoked {
            scope: params.stream.scope().clone(),
            revision,
            issuer: params.issuer.clone(),
            decided_at: params.now,
        })))
    }
}
