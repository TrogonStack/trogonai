use serde::{Deserialize, Serialize};
use trogon_team_service::TeamServiceError;

use super::{TrustedTeamRoleGrant, VerifiedTeamRolePlan};

/// Trusted role assignment written into `TEAM_ROLE_ASSIGNMENTS`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoleAssignmentRecord {
    pub version: u64,
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub agent_id: String,
    pub agent_revision: u64,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub claim_capacity: u64,
    pub expires_at: u64,
}

impl RoleAssignmentRecord {
    pub(super) fn from_verified(
        plan: &impl VerifiedTeamRolePlan,
        grant: &TrustedTeamRoleGrant,
    ) -> Result<Self, TeamServiceError> {
        let mut roles = grant.roles.clone();
        let mut capabilities = grant.capabilities.clone();
        roles.sort();
        roles.dedup();
        capabilities.sort();
        capabilities.dedup();
        let record = Self {
            version: 1,
            tenant_id: grant.tenant_id.clone(),
            project_id: plan.project_id().to_owned(),
            team_id: grant.team_id.clone(),
            agent_id: plan.agent_id().to_owned(),
            agent_revision: plan.agent_revision(),
            roles,
            capabilities,
            claim_capacity: grant.claim_capacity,
            expires_at: grant.expires_at,
        };
        record.validate()?;
        Ok(record)
    }

    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, TeamServiceError> {
        let record: Self = serde_json::from_slice(bytes).map_err(|_| TeamServiceError::InvalidInput)?;
        record.validate()?;
        Ok(record)
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>, TeamServiceError> {
        serde_json::to_vec(self).map_err(|_| TeamServiceError::Unavailable)
    }

    fn validate(&self) -> Result<(), TeamServiceError> {
        if self.version != 1
            || self.agent_revision == 0
            || self.tenant_id.is_empty()
            || self.project_id.is_empty()
            || self.team_id.is_empty()
            || self.agent_id.is_empty()
            || self.roles.is_empty()
            || self.expires_at == 0
            || self.roles.iter().any(|role| role.is_empty())
            || self.capabilities.iter().any(|capability| capability.is_empty())
            || self.roles.windows(2).any(|pair| pair[0] >= pair[1])
            || self.capabilities.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}
