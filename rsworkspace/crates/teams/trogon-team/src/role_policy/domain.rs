use std::collections::BTreeSet;
use std::num::NonZeroU64;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use super::RolePolicyError;
use crate::{AgentId, Budget, CapabilityId, RoleId, UnixMillis};

/// Independent identity that may publish and revoke a role-delegation ceiling.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct PolicyIssuerId(String);

impl PolicyIssuerId {
    pub fn new(value: impl Into<String>) -> Result<Self, RolePolicyError> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(RolePolicyError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for PolicyIssuerId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(D::Error::custom)
    }
}

/// Operator identity that may grant, reduce and revoke within a published ceiling.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct OperatorId(String);

impl OperatorId {
    pub fn new(value: impl Into<String>) -> Result<Self, RolePolicyError> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(RolePolicyError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for OperatorId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(D::Error::custom)
    }
}

/// Exact tenant, project, team and Agent revision that identify one role-policy stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RolePolicyScope {
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub agent_id: AgentId,
    pub agent_revision: NonZeroU64,
}

impl RolePolicyScope {
    pub fn new(
        tenant_id: impl Into<String>,
        project_id: impl Into<String>,
        team_id: impl Into<String>,
        agent_id: AgentId,
        agent_revision: u64,
    ) -> Result<Self, RolePolicyError> {
        let tenant_id = tenant_id.into();
        let project_id = project_id.into();
        let team_id = team_id.into();
        let agent_revision = NonZeroU64::new(agent_revision).ok_or(RolePolicyError::InvalidAgentRevision)?;
        let scope = Self {
            tenant_id,
            project_id,
            team_id,
            agent_id,
            agent_revision,
        };
        scope.validate()?;
        Ok(scope)
    }

    pub(super) fn validate(&self) -> Result<(), RolePolicyError> {
        if self.tenant_id.trim().is_empty() || self.project_id.trim().is_empty() || self.team_id.trim().is_empty() {
            return Err(RolePolicyError::InvalidScope);
        }
        if self.agent_id.as_str().trim().is_empty() {
            return Err(RolePolicyError::InvalidScope);
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for RolePolicyScope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            tenant_id: String,
            project_id: String,
            team_id: String,
            agent_id: AgentId,
            agent_revision: NonZeroU64,
        }

        let raw = Raw::deserialize(deserializer)?;
        let scope = Self {
            tenant_id: raw.tenant_id,
            project_id: raw.project_id,
            team_id: raw.team_id,
            agent_id: raw.agent_id,
            agent_revision: raw.agent_revision,
        };
        scope.validate().map_err(D::Error::custom)?;
        Ok(scope)
    }
}

/// Stream key for one Agent revision's role-delegation policy history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolePolicyStreamId {
    scope: RolePolicyScope,
    key: String,
}

impl RolePolicyStreamId {
    pub fn scope(&self) -> &RolePolicyScope {
        &self.scope
    }
}

impl TryFrom<RolePolicyScope> for RolePolicyStreamId {
    type Error = RolePolicyError;

    fn try_from(scope: RolePolicyScope) -> Result<Self, Self::Error> {
        scope.validate()?;
        let key = format!(
            "role-policy:{}:{}:{}:{}:{}:{}{}{}{}",
            scope.tenant_id.len(),
            scope.project_id.len(),
            scope.team_id.len(),
            scope.agent_id.as_str().len(),
            scope.agent_revision,
            scope.tenant_id,
            scope.project_id,
            scope.team_id,
            scope.agent_id.as_str(),
        );
        Ok(Self { scope, key })
    }
}

impl AsRef<str> for RolePolicyStreamId {
    fn as_ref(&self) -> &str {
        &self.key
    }
}

impl std::fmt::Display for RolePolicyStreamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key)
    }
}

/// Ceiling facts an independent policy issuer may publish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleCeiling {
    pub issuer: PolicyIssuerId,
    pub roles: BTreeSet<RoleId>,
    pub capabilities: BTreeSet<CapabilityId>,
    pub claim_capacity: Budget,
    pub expires_at: UnixMillis,
}

/// Live operator grant bounded by the published ceiling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorRoleGrant {
    pub operator: OperatorId,
    pub roles: BTreeSet<RoleId>,
    pub capabilities: BTreeSet<CapabilityId>,
    pub claim_capacity: Budget,
    pub expires_at: UnixMillis,
}

pub(super) fn require_distinct(issuer: &PolicyIssuerId, operator: &OperatorId) -> Result<(), RolePolicyError> {
    if issuer.as_str() == operator.as_str() {
        return Err(RolePolicyError::IdentityConflict);
    }
    Ok(())
}

pub(super) fn require_non_empty_roles(roles: &BTreeSet<RoleId>) -> Result<(), RolePolicyError> {
    if roles.is_empty() || roles.iter().any(|role| role.as_str().trim().is_empty()) {
        return Err(RolePolicyError::InvalidId);
    }
    Ok(())
}

pub(super) fn within_ceiling(
    ceiling: &RoleCeiling,
    roles: &BTreeSet<RoleId>,
    capabilities: &BTreeSet<CapabilityId>,
    claim_capacity: Budget,
    expires_at: UnixMillis,
) -> Result<(), RolePolicyError> {
    if !roles.is_subset(&ceiling.roles) || !capabilities.is_subset(&ceiling.capabilities) {
        return Err(RolePolicyError::AboveCeiling);
    }
    if claim_capacity > ceiling.claim_capacity || expires_at > ceiling.expires_at {
        return Err(RolePolicyError::AboveCeiling);
    }
    Ok(())
}

pub(super) fn is_reduction(prior: &OperatorRoleGrant, next: &OperatorRoleGrant) -> bool {
    next.operator == prior.operator
        && next.roles.is_subset(&prior.roles)
        && next.capabilities.is_subset(&prior.capabilities)
        && next.claim_capacity <= prior.claim_capacity
        && next.expires_at <= prior.expires_at
        && (next.roles != prior.roles
            || next.capabilities != prior.capabilities
            || next.claim_capacity != prior.claim_capacity
            || next.expires_at != prior.expires_at)
}

pub(super) fn require_future(now: UnixMillis, expires_at: UnixMillis) -> Result<(), RolePolicyError> {
    if expires_at <= now {
        return Err(RolePolicyError::InvalidExpiry);
    }
    Ok(())
}
