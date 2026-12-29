//! Human administrator API for existing Team role grants.
//!
//! There is no independent browser-supplied ceiling. Creation stays on the
//! trusted policy-owner [`super::TeamRolePublisher::assign`] path. This adapter
//! only reads, reduces and revokes a live grant under Project administrator
//! rights and live Team/Agent evidence.

use super::{ManagedRoleAccess, RoleAssignmentRecord, TrustedTeamRoleGrant, VerifiedTeamRolePlan};
use trogon_team_service::{TeamCaller, TeamOperation, TeamPolicy, TeamServiceError};
use trogonai_proto::teams::{TeamId, TeamScope};

/// Observed grant facts for a Project administrator, including the KV fencing revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleGrantView {
    pub agent_id: String,
    pub agent_revision: u64,
    pub revision: u64,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub claim_capacity: u64,
    pub expires_at: u64,
}

/// Shrink an existing trusted grant. The live grant is the only ceiling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReduceRoleGrant {
    pub team_id: String,
    pub agent_id: String,
    pub agent_revision: u64,
    pub expected_revision: u64,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub claim_capacity: u64,
    pub expires_at: u64,
}

/// Revoke an existing trusted grant at an exact revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeRoleGrant {
    pub team_id: String,
    pub agent_id: String,
    pub agent_revision: u64,
    pub expected_revision: u64,
}

/// Trusted host adapter for human role-grant management.
pub struct TeamRoleGrantApi<'a, P> {
    access: &'a ManagedRoleAccess,
    policy: &'a P,
}

impl<'a, P: TeamPolicy> TeamRoleGrantApi<'a, P> {
    /// Use the same scope, role bucket and policy as the host serving claims.
    pub fn new(access: &'a ManagedRoleAccess, policy: &'a P) -> Self {
        Self { access, policy }
    }

    /// Read the live grant for one Agent. Missing grants are not found.
    pub async fn get(
        &self,
        caller: &TeamCaller,
        team_id: &str,
        agent_id: &str,
        agent_revision: u64,
    ) -> Result<RoleGrantView, TeamServiceError> {
        self.authorize(caller, team_id).await?;
        let (entry, record) = self.access.stored_grant(team_id, agent_id).await?;
        if record.agent_revision != agent_revision {
            return Err(TeamServiceError::Conflict);
        }
        self.access.recheck_standing(&record).await?;
        self.authorize(caller, team_id).await?;
        let (current, _) = self.access.stored_grant(team_id, agent_id).await?;
        if current.revision != entry.revision {
            return Err(TeamServiceError::Conflict);
        }
        Ok(view(&record, entry.revision))
    }

    /// Replace a grant only when the request is a reduction of the live ceiling.
    pub async fn reduce(
        &self,
        caller: &TeamCaller,
        request: &ReduceRoleGrant,
    ) -> Result<RoleGrantView, TeamServiceError> {
        if request.expected_revision == 0 || request.agent_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        self.authorize(caller, &request.team_id).await?;
        let (entry, record) = self.access.stored_grant(&request.team_id, &request.agent_id).await?;
        if entry.revision != request.expected_revision || record.agent_revision != request.agent_revision {
            return Err(TeamServiceError::Conflict);
        }
        self.access.recheck_standing(&record).await?;
        let next = TrustedTeamRoleGrant {
            tenant_id: self.access.tenant.value.clone(),
            team_id: request.team_id.clone(),
            roles: request.roles.clone(),
            capabilities: request.capabilities.clone(),
            claim_capacity: request.claim_capacity,
            expires_at: request.expires_at,
        };
        next.validate()?;
        if !is_reduction(&record, &next) {
            return Err(TeamServiceError::Denied);
        }
        let prior = record.grant();
        let plan = StoredGrantPlan(&record);
        self.authorize(caller, &request.team_id).await?;
        let revision = self
            .access
            .grants
            .replace(&plan, &prior, &next, request.expected_revision)
            .await?;
        let current = self
            .get(caller, &request.team_id, &request.agent_id, request.agent_revision)
            .await?;
        if current.revision != revision {
            return Err(TeamServiceError::Conflict);
        }
        Ok(current)
    }

    /// Revocation is allowed after membership removal. Return the revision
    /// that was removed, not a guessed next bucket sequence.
    pub async fn revoke(&self, caller: &TeamCaller, request: &RevokeRoleGrant) -> Result<u64, TeamServiceError> {
        if request.expected_revision == 0 || request.agent_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        self.authorize(caller, &request.team_id).await?;
        let (entry, record) = self.access.stored_grant(&request.team_id, &request.agent_id).await?;
        if entry.revision != request.expected_revision || record.agent_revision != request.agent_revision {
            return Err(TeamServiceError::Conflict);
        }
        let grant = record.grant();
        let plan = StoredGrantPlan(&record);
        self.authorize(caller, &request.team_id).await?;
        self.access
            .grants
            .revoke(&plan, &grant, request.expected_revision)
            .await?;
        self.authorize(caller, &request.team_id).await?;
        Ok(request.expected_revision)
    }

    async fn authorize(&self, caller: &TeamCaller, team_id: &str) -> Result<(), TeamServiceError> {
        if caller.tenant() != &self.access.tenant || team_id.is_empty() {
            return Err(TeamServiceError::Denied);
        }
        let scope = TeamScope {
            tenant_id: self.access.tenant.clone().into(),
            project_id: self.access.project.clone().into(),
            team_id: TeamId {
                value: Some(team_id.to_owned()),
            }
            .into(),
        };
        self.policy
            .authorize(caller.principal(), &scope, TeamOperation::ManageRoles)
            .await
    }
}

impl RoleAssignmentRecord {
    fn grant(&self) -> TrustedTeamRoleGrant {
        TrustedTeamRoleGrant {
            tenant_id: self.tenant_id.clone(),
            team_id: self.team_id.clone(),
            roles: self.roles.clone(),
            capabilities: self.capabilities.clone(),
            claim_capacity: self.claim_capacity,
            expires_at: self.expires_at,
        }
    }
}

// Only reuse the pin read from the protected record for a conditional change.
struct StoredGrantPlan<'a>(&'a RoleAssignmentRecord);

impl super::plan::sealed::Sealed for StoredGrantPlan<'_> {
    fn ready_configuration_digest(&self) -> Option<[u8; 32]> {
        // An administrator can only remove authority from this exact revision.
        None
    }
}

impl VerifiedTeamRolePlan for StoredGrantPlan<'_> {
    fn project_id(&self) -> &str {
        &self.0.project_id
    }
    fn agent_id(&self) -> &str {
        &self.0.agent_id
    }
    fn agent_revision(&self) -> u64 {
        self.0.agent_revision
    }
}

fn view(record: &RoleAssignmentRecord, revision: u64) -> RoleGrantView {
    RoleGrantView {
        agent_id: record.agent_id.clone(),
        agent_revision: record.agent_revision,
        revision,
        roles: record.roles.clone(),
        capabilities: record.capabilities.clone(),
        claim_capacity: record.claim_capacity,
        expires_at: record.expires_at,
    }
}

fn is_reduction(prior: &RoleAssignmentRecord, next: &TrustedTeamRoleGrant) -> bool {
    let mut roles = next.roles.clone();
    let mut capabilities = next.capabilities.clone();
    roles.sort();
    roles.dedup();
    capabilities.sort();
    capabilities.dedup();
    roles.len() == next.roles.len()
        && capabilities.len() == next.capabilities.len()
        && (roles != prior.roles
            || capabilities != prior.capabilities
            || next.claim_capacity != prior.claim_capacity
            || next.expires_at != prior.expires_at)
        && roles.iter().all(|role| prior.roles.binary_search(role).is_ok())
        && capabilities
            .iter()
            .all(|capability| prior.capabilities.binary_search(capability).is_ok())
        && next.claim_capacity <= prior.claim_capacity
        && next.expires_at <= prior.expires_at
        && next.tenant_id == prior.tenant_id
        && next.team_id == prior.team_id
}
