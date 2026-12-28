use serde::{Deserialize, Serialize};
use trogon_team_service::TeamServiceError;

use super::{TrustedTeamSessionRuntime, VerifiedTeamSessionPlan};

/// Trusted Session owner record written into `TEAM_SESSIONS`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionOwnerRecord {
    pub version: u64,
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub agent_id: String,
    pub session_id: String,
    pub agent_revision: u64,
    pub collaboration_ref: String,
    pub installation_id: String,
    pub native_session_id: String,
    pub caller_id: String,
}

impl SessionOwnerRecord {
    pub(super) fn from_verified(
        plan: &impl VerifiedTeamSessionPlan,
        runtime: &TrustedTeamSessionRuntime,
    ) -> Result<Self, TeamServiceError> {
        let record = Self {
            version: 1,
            tenant_id: runtime.tenant_id.clone(),
            project_id: plan.project_id().to_owned(),
            team_id: runtime.team_id.clone(),
            agent_id: plan.agent_id().to_owned(),
            session_id: plan.session_id().to_owned(),
            agent_revision: plan.agent_revision(),
            collaboration_ref: runtime.collaboration_ref.clone(),
            installation_id: runtime.installation_id.clone(),
            native_session_id: runtime.native_session_id.clone(),
            caller_id: runtime.caller_id.clone(),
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
            || self.session_id.is_empty()
            || self.collaboration_ref.is_empty()
            || self.installation_id.is_empty()
            || self.native_session_id.is_empty()
            || self.caller_id.is_empty()
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}
