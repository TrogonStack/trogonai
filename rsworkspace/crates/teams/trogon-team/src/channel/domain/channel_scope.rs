use serde::{Deserialize, Serialize};

use super::super::ChannelError;

/// Tenant, project, team and channel selectors retained on every event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelScope {
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub channel_id: String,
}

impl ChannelScope {
    pub fn new(
        tenant_id: impl Into<String>,
        project_id: impl Into<String>,
        team_id: impl Into<String>,
        channel_id: impl Into<String>,
    ) -> Result<Self, ChannelError> {
        let scope = Self {
            tenant_id: tenant_id.into(),
            project_id: project_id.into(),
            team_id: team_id.into(),
            channel_id: channel_id.into(),
        };
        scope.validate()?;
        Ok(scope)
    }

    pub(crate) fn validate(&self) -> Result<(), ChannelError> {
        if [&self.tenant_id, &self.project_id, &self.team_id, &self.channel_id]
            .iter()
            .any(|id| {
                id.trim().is_empty() || id.trim() != id.as_str() || id.len() > 128 || id.chars().any(char::is_control)
            })
        {
            return Err(ChannelError::InvalidScope);
        }
        Ok(())
    }
}
