use trogon_team_service::TeamServiceError;

/// Effective role grant facts only the trusted policy publisher may supply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedTeamRoleGrant {
    pub tenant_id: String,
    pub team_id: String,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub claim_capacity: u64,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    pub expires_at: u64,
}

impl TrustedTeamRoleGrant {
    pub fn validate(&self) -> Result<(), TeamServiceError> {
        if self.tenant_id.is_empty()
            || self.team_id.is_empty()
            || self.roles.is_empty()
            || self.expires_at == 0
            || self.roles.iter().any(|role| role.is_empty())
            || self.capabilities.iter().any(|capability| capability.is_empty())
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}
