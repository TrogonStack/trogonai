use trogon_session_plan::{AgentRevisionHistoryError, AgentRevisionReadError, AgentRevisionReader};
use trogon_team_service::{AgentDirectory, TeamServiceError};
use trogonai_proto::teams::{AgentId, AgentLifecycle, ProjectId, TenantId};

/// A protected Agent registry reader bound by the trusted host to one tenant and project.
/// TeamPolicy verifies current placement, since the registry only records creation placement.
#[derive(Clone)]
pub struct ProjectAgentDirectory {
    tenant: TenantId,
    project: ProjectId,
    reader: AgentRevisionReader,
}

impl ProjectAgentDirectory {
    pub fn new(tenant: TenantId, project: ProjectId, reader: AgentRevisionReader) -> Result<Self, TeamServiceError> {
        if tenant.value.is_empty() || project.value.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(Self {
            tenant,
            project,
            reader,
        })
    }
}

impl AgentDirectory for ProjectAgentDirectory {
    async fn lifecycle(
        &self,
        tenant: &TenantId,
        project: &ProjectId,
        agent: &AgentId,
    ) -> Result<AgentLifecycle, TeamServiceError> {
        if tenant != &self.tenant || project != &self.project {
            return Err(TeamServiceError::Denied);
        }
        // Every Agent starts at revision 1. The reader replays the entire history
        // for current lifecycle, and membership never pins an execution revision.
        self.reader
            .resolve(&agent.value, 1)
            .await
            .map(|read| read.lifecycle())
            .map_err(|error| match error {
                AgentRevisionReadError::MissingHistory | AgentRevisionReadError::RevisionNotFound => {
                    TeamServiceError::AgentUnavailable
                }
                AgentRevisionReadError::History(AgentRevisionHistoryError::InvalidAgentId) => {
                    TeamServiceError::InvalidInput
                }
                _ => TeamServiceError::Unavailable,
            })
    }
}

#[cfg(test)]
mod tests;
