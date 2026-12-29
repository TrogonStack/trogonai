use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogon_decider::{Decider, Decision, Evolve};

use super::{
    GrantOperatorRole, GrantOperatorRoleParams, OperatorRoleGrant, PublishRoleCeiling, PublishRoleCeilingParams,
    ROLE_POLICY_HISTORY_LIMIT, ReduceOperatorRole, ReduceOperatorRoleParams, RevokeOperatorRole,
    RevokeOperatorRoleParams, RevokeRoleCeiling, RevokeRoleCeilingParams, RoleCeiling, RolePolicyError,
    RolePolicyEvent, RolePolicyScope, RolePolicyStreamId,
    constants::{ROLE_POLICY_GRANT_MUTATION_RESERVE, ROLE_POLICY_GRANT_REVOKE_RESERVE},
    events::{OperatorRoleGranted, OperatorRoleReduced, OperatorRoleRevoked, RoleCeilingPublished, RoleCeilingRevoked},
};

/// Durable snapshot of one role-policy stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RolePolicySnapshot {
    pub scope: Option<RolePolicyScope>,
    pub revision: Option<u64>,
    pub phase: RolePolicyPhase,
}

/// Lifecycle phase after replaying the ordered history.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum RolePolicyPhase {
    #[default]
    Missing,
    Bound {
        ceiling: RoleCeiling,
        grant: Option<OperatorRoleGrant>,
    },
    CeilingRevoked {
        issuer: super::PolicyIssuerId,
    },
}

/// Replay of one Agent revision's role-delegation policy history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RolePolicyState(RolePolicySnapshot);

impl RolePolicyState {
    pub fn snapshot(&self) -> &RolePolicySnapshot {
        &self.0
    }

    pub fn phase(&self) -> &RolePolicyPhase {
        &self.0.phase
    }

    pub fn revision(&self) -> Option<u64> {
        self.0.revision
    }

    pub fn ceiling(&self) -> Option<&RoleCeiling> {
        match &self.0.phase {
            RolePolicyPhase::Bound { ceiling, .. } => Some(ceiling),
            RolePolicyPhase::Missing | RolePolicyPhase::CeilingRevoked { .. } => None,
        }
    }

    pub fn grant(&self) -> Option<&OperatorRoleGrant> {
        match &self.0.phase {
            RolePolicyPhase::Bound { grant, .. } => grant.as_ref(),
            RolePolicyPhase::Missing | RolePolicyPhase::CeilingRevoked { .. } => None,
        }
    }

    pub fn replay(stream: &RolePolicyStreamId, events: &[RolePolicyEvent]) -> Result<Self, RolePolicyError> {
        let state = events.iter().try_fold(Self::default(), Self::evolve)?;
        if !events.is_empty() && state.0.scope.as_ref() != Some(stream.scope()) {
            return Err(RolePolicyError::WrongStream);
        }
        Ok(state)
    }

    pub(super) fn require_missing(&self) -> Result<(), RolePolicyError> {
        match self.0.phase {
            RolePolicyPhase::Missing => Ok(()),
            RolePolicyPhase::CeilingRevoked { .. } => Err(RolePolicyError::CeilingRevoked),
            RolePolicyPhase::Bound { .. } => Err(RolePolicyError::AlreadyBound),
        }
    }

    pub(super) fn require_scope(&self, scope: &RolePolicyScope) -> Result<(), RolePolicyError> {
        match &self.0.scope {
            Some(current) if current == scope => Ok(()),
            Some(_) => Err(RolePolicyError::WrongStream),
            None => Err(RolePolicyError::MissingCeiling),
        }
    }

    pub(super) fn next_revision(
        &self,
        stream: &RolePolicyStreamId,
        expected: NonZeroU64,
        reserved_after: u64,
    ) -> Result<u64, RolePolicyError> {
        self.require_scope(stream.scope())?;
        let current = self.0.revision.ok_or(RolePolicyError::InvalidSnapshot)?;
        if current != expected.get() {
            return Err(RolePolicyError::StaleRevision);
        }
        let next = current.checked_add(1).ok_or(RolePolicyError::InvalidRevision)?;
        let max_next = ROLE_POLICY_HISTORY_LIMIT.get().saturating_sub(reserved_after);
        if next > max_next {
            return Err(RolePolicyError::HistoryLimit);
        }
        Ok(next)
    }

    pub(super) fn next_grant_mutation_revision(
        &self,
        stream: &RolePolicyStreamId,
        expected: NonZeroU64,
    ) -> Result<u64, RolePolicyError> {
        self.next_revision(stream, expected, ROLE_POLICY_GRANT_MUTATION_RESERVE)
    }

    pub(super) fn next_grant_revoke_revision(
        &self,
        stream: &RolePolicyStreamId,
        expected: NonZeroU64,
    ) -> Result<u64, RolePolicyError> {
        self.next_revision(stream, expected, ROLE_POLICY_GRANT_REVOKE_RESERVE)
    }

    pub(super) fn next_ceiling_revoke_revision(
        &self,
        stream: &RolePolicyStreamId,
        expected: NonZeroU64,
    ) -> Result<u64, RolePolicyError> {
        self.next_revision(stream, expected, 0)
    }

    fn require_next(&self, scope: &RolePolicyScope, revision: u64) -> Result<(), RolePolicyError> {
        self.require_scope(scope)?;
        let current = self.0.revision.ok_or(RolePolicyError::InvalidSnapshot)?;
        let next = current.checked_add(1).ok_or(RolePolicyError::InvalidRevision)?;
        if revision > ROLE_POLICY_HISTORY_LIMIT.get() {
            return Err(RolePolicyError::HistoryLimit);
        }
        if revision != next {
            return Err(RolePolicyError::InvalidRevision);
        }
        Ok(())
    }

    fn expected_revision(revision: u64) -> Result<NonZeroU64, RolePolicyError> {
        let prior = revision.checked_sub(1).ok_or(RolePolicyError::InvalidRevision)?;
        NonZeroU64::new(prior).ok_or(RolePolicyError::InvalidRevision)
    }

    fn stream_for(scope: &RolePolicyScope) -> Result<RolePolicyStreamId, RolePolicyError> {
        RolePolicyStreamId::try_from(scope.clone())
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "replay must re-decide through the Decider API before applying a stored event"
    )]
    fn require_canonical<C>(state: &Self, command: &C, event: &RolePolicyEvent) -> Result<(), RolePolicyError>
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

    fn validate_event(&self, event: &RolePolicyEvent) -> Result<(), RolePolicyError> {
        match event {
            RolePolicyEvent::CeilingPublished(published) => {
                let command = PublishRoleCeiling::new(PublishRoleCeilingParams {
                    stream: Self::stream_for(&published.scope)?,
                    issuer: published.issuer.clone(),
                    roles: published.roles.clone(),
                    capabilities: published.capabilities.clone(),
                    claim_capacity: published.claim_capacity,
                    now: published.decided_at,
                    expires_at: published.expires_at,
                });
                Self::require_canonical(self, &command, event)
            }
            RolePolicyEvent::RoleGranted(granted) => {
                let command = GrantOperatorRole::new(GrantOperatorRoleParams {
                    stream: Self::stream_for(&granted.scope)?,
                    expected_revision: Self::expected_revision(granted.revision)?,
                    operator: granted.operator.clone(),
                    roles: granted.roles.clone(),
                    capabilities: granted.capabilities.clone(),
                    claim_capacity: granted.claim_capacity,
                    now: granted.decided_at,
                    expires_at: granted.expires_at,
                });
                Self::require_canonical(self, &command, event)
            }
            RolePolicyEvent::RoleReduced(reduced) => {
                let command = ReduceOperatorRole::new(ReduceOperatorRoleParams {
                    stream: Self::stream_for(&reduced.scope)?,
                    expected_revision: Self::expected_revision(reduced.revision)?,
                    operator: reduced.operator.clone(),
                    roles: reduced.roles.clone(),
                    capabilities: reduced.capabilities.clone(),
                    claim_capacity: reduced.claim_capacity,
                    now: reduced.decided_at,
                    expires_at: reduced.expires_at,
                });
                Self::require_canonical(self, &command, event)
            }
            RolePolicyEvent::RoleRevoked(revoked) => {
                let command = RevokeOperatorRole::new(RevokeOperatorRoleParams {
                    stream: Self::stream_for(&revoked.scope)?,
                    expected_revision: Self::expected_revision(revoked.revision)?,
                    actor: revoked.actor.clone(),
                    now: revoked.decided_at,
                });
                Self::require_canonical(self, &command, event)
            }
            RolePolicyEvent::CeilingRevoked(revoked) => {
                let command = RevokeRoleCeiling::new(RevokeRoleCeilingParams {
                    stream: Self::stream_for(&revoked.scope)?,
                    expected_revision: Self::expected_revision(revoked.revision)?,
                    issuer: revoked.issuer.clone(),
                    now: revoked.decided_at,
                });
                Self::require_canonical(self, &command, event)
            }
        }
    }

    fn apply_ceiling_published(&mut self, event: &RoleCeilingPublished) -> Result<(), RolePolicyError> {
        self.require_missing()?;
        if event.revision != 1 {
            return Err(RolePolicyError::InvalidRevision);
        }
        self.0.scope = Some(event.scope.clone());
        self.0.revision = Some(event.revision);
        self.0.phase = RolePolicyPhase::Bound {
            ceiling: RoleCeiling {
                issuer: event.issuer.clone(),
                roles: event.roles.clone(),
                capabilities: event.capabilities.clone(),
                claim_capacity: event.claim_capacity,
                expires_at: event.expires_at,
            },
            grant: None,
        };
        Ok(())
    }

    fn apply_role_granted(&mut self, event: &OperatorRoleGranted) -> Result<(), RolePolicyError> {
        self.require_next(&event.scope, event.revision)?;
        let RolePolicyPhase::Bound { grant, .. } = &mut self.0.phase else {
            return Err(RolePolicyError::MissingCeiling);
        };
        if grant.is_some() {
            return Err(RolePolicyError::GrantPresent);
        }
        *grant = Some(OperatorRoleGrant {
            operator: event.operator.clone(),
            roles: event.roles.clone(),
            capabilities: event.capabilities.clone(),
            claim_capacity: event.claim_capacity,
            expires_at: event.expires_at,
        });
        self.0.revision = Some(event.revision);
        Ok(())
    }

    fn apply_role_reduced(&mut self, event: &OperatorRoleReduced) -> Result<(), RolePolicyError> {
        self.require_next(&event.scope, event.revision)?;
        let RolePolicyPhase::Bound { grant, .. } = &mut self.0.phase else {
            return Err(RolePolicyError::MissingCeiling);
        };
        let Some(current) = grant.as_mut() else {
            return Err(RolePolicyError::MissingGrant);
        };
        *current = OperatorRoleGrant {
            operator: event.operator.clone(),
            roles: event.roles.clone(),
            capabilities: event.capabilities.clone(),
            claim_capacity: event.claim_capacity,
            expires_at: event.expires_at,
        };
        self.0.revision = Some(event.revision);
        Ok(())
    }

    fn apply_role_revoked(&mut self, event: &OperatorRoleRevoked) -> Result<(), RolePolicyError> {
        self.require_next(&event.scope, event.revision)?;
        let RolePolicyPhase::Bound { grant, .. } = &mut self.0.phase else {
            return Err(RolePolicyError::MissingCeiling);
        };
        if grant.is_none() {
            return Err(RolePolicyError::MissingGrant);
        }
        *grant = None;
        self.0.revision = Some(event.revision);
        Ok(())
    }

    fn apply_ceiling_revoked(&mut self, event: &RoleCeilingRevoked) -> Result<(), RolePolicyError> {
        self.require_next(&event.scope, event.revision)?;
        let RolePolicyPhase::Bound { .. } = &self.0.phase else {
            return Err(RolePolicyError::MissingCeiling);
        };
        self.0.phase = RolePolicyPhase::CeilingRevoked {
            issuer: event.issuer.clone(),
        };
        self.0.revision = Some(event.revision);
        Ok(())
    }
}

impl Evolve<RolePolicyEvent> for RolePolicyState {
    type Error = RolePolicyError;

    fn evolve(mut self, event: &RolePolicyEvent) -> Result<Self, RolePolicyError> {
        self.validate_event(event)?;
        match event {
            RolePolicyEvent::CeilingPublished(event) => self.apply_ceiling_published(event)?,
            RolePolicyEvent::RoleGranted(event) => self.apply_role_granted(event)?,
            RolePolicyEvent::RoleReduced(event) => self.apply_role_reduced(event)?,
            RolePolicyEvent::RoleRevoked(event) => self.apply_role_revoked(event)?,
            RolePolicyEvent::CeilingRevoked(event) => self.apply_ceiling_revoked(event)?,
        }
        Ok(self)
    }
}
