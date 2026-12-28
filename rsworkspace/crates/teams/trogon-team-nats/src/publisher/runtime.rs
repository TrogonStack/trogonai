use trogon_team_service::TeamServiceError;

/// Binding facts only the trusted Session runtime may supply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedTeamSessionRuntime {
    pub tenant_id: String,
    pub team_id: String,
    pub installation_id: String,
    pub native_session_id: String,
    pub caller_id: String,
    pub collaboration_ref: String,
}

impl TrustedTeamSessionRuntime {
    pub fn validate(&self) -> Result<(), TeamServiceError> {
        if self.tenant_id.is_empty()
            || self.team_id.is_empty()
            || self.installation_id.is_empty()
            || self.native_session_id.is_empty()
            || self.caller_id.is_empty()
            || self.collaboration_ref.is_empty()
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}
