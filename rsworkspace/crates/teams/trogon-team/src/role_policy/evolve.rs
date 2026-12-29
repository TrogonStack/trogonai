use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, Evolve};

use super::{
    GrantOperatorRole, GrantOperatorRoleParams, PublishRoleCeiling, PublishRoleCeilingParams, ReduceOperatorRole,
    ReduceOperatorRoleParams, RevokeOperatorRole, RevokeOperatorRoleParams, RevokeRoleCeiling, RevokeRoleCeilingParams,
    RolePolicyError, RolePolicyEvent, RolePolicyScope, RolePolicyState, RolePolicyStreamId,
};

#[allow(
    clippy::disallowed_methods,
    reason = "replay must re-decide through the Decider API before applying a stored event"
)]
fn require_canonical<C>(state: &RolePolicyState, command: &C, event: &RolePolicyEvent) -> Result<(), RolePolicyError>
where
    C: Decider<State = RolePolicyState, Event = RolePolicyEvent, DecideError = RolePolicyError>,
{
    match C::decide(state, command)? {
        Decision::Events(events) => {
            if events.len() != 1 || events.first() != event {
                return Err(RolePolicyError::EventMismatch);
            }
            Ok(())
        }
        _ => Err(RolePolicyError::EventMismatch),
    }
}

fn expected_revision(revision: u64) -> Result<NonZeroU64, RolePolicyError> {
    let prior = revision.checked_sub(1).ok_or(RolePolicyError::InvalidRevision)?;
    NonZeroU64::new(prior).ok_or(RolePolicyError::InvalidRevision)
}

fn stream_for(scope: &RolePolicyScope) -> Result<RolePolicyStreamId, RolePolicyError> {
    RolePolicyStreamId::try_from(scope.clone())
}

fn validate_event(state: &RolePolicyState, event: &RolePolicyEvent) -> Result<(), RolePolicyError> {
    match event {
        RolePolicyEvent::CeilingPublished(published) => {
            let command = PublishRoleCeiling::new(PublishRoleCeilingParams {
                stream: stream_for(&published.scope)?,
                issuer: published.issuer.clone(),
                roles: published.roles.clone(),
                capabilities: published.capabilities.clone(),
                claim_capacity: published.claim_capacity,
                now: published.decided_at,
                expires_at: published.expires_at,
            });
            require_canonical(state, &command, event)
        }
        RolePolicyEvent::RoleGranted(granted) => {
            let command = GrantOperatorRole::new(GrantOperatorRoleParams {
                stream: stream_for(&granted.scope)?,
                expected_revision: expected_revision(granted.revision)?,
                operator: granted.operator.clone(),
                roles: granted.roles.clone(),
                capabilities: granted.capabilities.clone(),
                claim_capacity: granted.claim_capacity,
                now: granted.decided_at,
                expires_at: granted.expires_at,
            });
            require_canonical(state, &command, event)
        }
        RolePolicyEvent::RoleReduced(reduced) => {
            let command = ReduceOperatorRole::new(ReduceOperatorRoleParams {
                stream: stream_for(&reduced.scope)?,
                expected_revision: expected_revision(reduced.revision)?,
                operator: reduced.operator.clone(),
                roles: reduced.roles.clone(),
                capabilities: reduced.capabilities.clone(),
                claim_capacity: reduced.claim_capacity,
                now: reduced.decided_at,
                expires_at: reduced.expires_at,
            });
            require_canonical(state, &command, event)
        }
        RolePolicyEvent::RoleRevoked(revoked) => {
            let command = RevokeOperatorRole::new(RevokeOperatorRoleParams {
                stream: stream_for(&revoked.scope)?,
                expected_revision: expected_revision(revoked.revision)?,
                actor: revoked.actor.clone(),
                now: revoked.decided_at,
            });
            require_canonical(state, &command, event)
        }
        RolePolicyEvent::CeilingRevoked(revoked) => {
            let command = RevokeRoleCeiling::new(RevokeRoleCeilingParams {
                stream: stream_for(&revoked.scope)?,
                expected_revision: expected_revision(revoked.revision)?,
                issuer: revoked.issuer.clone(),
                now: revoked.decided_at,
            });
            require_canonical(state, &command, event)
        }
    }
}

impl Evolve<RolePolicyEvent> for RolePolicyState {
    type Error = RolePolicyError;

    fn evolve(mut self, event: &RolePolicyEvent) -> Result<Self, RolePolicyError> {
        validate_event(&self, event)?;
        self.apply_event(event)?;
        Ok(self)
    }
}
