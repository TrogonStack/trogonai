use async_nats::jetstream;
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};

use crate::{TeamHierarchy, authority::Authority, constants::RESOURCE_HIERARCHY};

/// Reads the hierarchy owner's current placement in the tenant account.
/// The owner writes `live` to `projects.<hex tenant>.<hex project>` and the raw
/// Project ID to `agents.<hex tenant>.<hex agent>`. A move replaces one value.
pub struct LiveTeamHierarchy {
    authority: Authority,
    tenant: TenantId,
    project: ProjectId,
}

impl LiveTeamHierarchy {
    pub async fn open(
        account: &jetstream::Context,
        tenant: TenantId,
        project: ProjectId,
    ) -> Result<Self, TeamServiceError> {
        if tenant.value.is_empty() || project.value.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(Self {
            authority: Authority::open(account, RESOURCE_HIERARCHY).await?,
            tenant,
            project,
        })
    }
}

impl TeamHierarchy for LiveTeamHierarchy {
    async fn project_is_live(&self, tenant: &TenantId, project: &ProjectId) -> Result<bool, TeamServiceError> {
        if tenant != &self.tenant || project != &self.project {
            return Ok(false);
        }
        let key = format!(
            "projects.{}.{}",
            hex::encode(&tenant.value),
            hex::encode(&project.value)
        );
        Ok(self
            .authority
            .read(&key)
            .await?
            .is_some_and(|entry| entry.value.as_ref() == b"live"))
    }

    async fn agent_belongs_to_project(
        &self,
        tenant: &TenantId,
        project: &ProjectId,
        agent: &AgentId,
    ) -> Result<bool, TeamServiceError> {
        if tenant != &self.tenant || project != &self.project || agent.value.is_empty() {
            return Ok(false);
        }
        let key = format!("agents.{}.{}", hex::encode(&tenant.value), hex::encode(&agent.value));
        Ok(self
            .authority
            .read(&key)
            .await?
            .is_some_and(|entry| entry.value.as_ref() == project.value.as_bytes()))
    }
}

#[cfg(test)]
mod tests;
