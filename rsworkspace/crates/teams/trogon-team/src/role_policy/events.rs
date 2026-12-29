use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{OperatorId, PolicyIssuerId, RolePolicyScope};
use crate::{Budget, CapabilityId, RoleId, UnixMillis};

/// Ordered audit history of one Agent revision's role-delegation policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum RolePolicyEvent {
    CeilingPublished(RoleCeilingPublished),
    RoleGranted(OperatorRoleGranted),
    RoleReduced(OperatorRoleReduced),
    RoleRevoked(OperatorRoleRevoked),
    CeilingRevoked(RoleCeilingRevoked),
}

impl RolePolicyEvent {
    pub fn revision(&self) -> u64 {
        match self {
            Self::CeilingPublished(event) => event.revision,
            Self::RoleGranted(event) => event.revision,
            Self::RoleReduced(event) => event.revision,
            Self::RoleRevoked(event) => event.revision,
            Self::CeilingRevoked(event) => event.revision,
        }
    }

    pub fn scope(&self) -> &RolePolicyScope {
        match self {
            Self::CeilingPublished(event) => &event.scope,
            Self::RoleGranted(event) => &event.scope,
            Self::RoleReduced(event) => &event.scope,
            Self::RoleRevoked(event) => &event.scope,
            Self::CeilingRevoked(event) => &event.scope,
        }
    }
}

/// Typed audit fact: an independent issuer published a time-bounded ceiling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleCeilingPublished {
    pub scope: RolePolicyScope,
    pub revision: u64,
    pub issuer: PolicyIssuerId,
    pub roles: BTreeSet<RoleId>,
    pub capabilities: BTreeSet<CapabilityId>,
    pub claim_capacity: Budget,
    pub expires_at: UnixMillis,
    pub decided_at: UnixMillis,
}

/// Typed audit fact: an operator granted roles within the live ceiling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorRoleGranted {
    pub scope: RolePolicyScope,
    pub revision: u64,
    pub issuer: PolicyIssuerId,
    pub operator: OperatorId,
    pub roles: BTreeSet<RoleId>,
    pub capabilities: BTreeSet<CapabilityId>,
    pub claim_capacity: Budget,
    pub expires_at: UnixMillis,
    pub decided_at: UnixMillis,
}

/// Typed audit fact: an operator reduced a live grant without elevation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorRoleReduced {
    pub scope: RolePolicyScope,
    pub revision: u64,
    pub issuer: PolicyIssuerId,
    pub operator: OperatorId,
    pub roles: BTreeSet<RoleId>,
    pub capabilities: BTreeSet<CapabilityId>,
    pub claim_capacity: Budget,
    pub expires_at: UnixMillis,
    pub decided_at: UnixMillis,
}

/// Typed audit fact: an operator or issuer revoked the live grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorRoleRevoked {
    pub scope: RolePolicyScope,
    pub revision: u64,
    pub issuer: PolicyIssuerId,
    pub operator: OperatorId,
    pub actor: RolePolicyActor,
    pub decided_at: UnixMillis,
}

/// Typed audit fact: the policy issuer revoked the ceiling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleCeilingRevoked {
    pub scope: RolePolicyScope,
    pub revision: u64,
    pub issuer: PolicyIssuerId,
    pub decided_at: UnixMillis,
}

/// Actor recorded on grant revocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id")]
pub enum RolePolicyActor {
    Issuer(PolicyIssuerId),
    Operator(OperatorId),
}
