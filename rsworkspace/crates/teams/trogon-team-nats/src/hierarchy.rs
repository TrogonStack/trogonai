//! Live hierarchy reads for Team admission, plus the owner-side projection adapter.
//!
//! Team hosts and consumers open [`LiveTeamHierarchy`] and never receive write
//! access through this module. The trusted hierarchy owner publishes through
//! [`ResourceHierarchyProjection`], fed by authenticated Project lifecycle via
//! [`ProjectLifecyclePublisher`] and [`ProjectLifecycleFeed`], and by committed
//! placement via [`AgentPlacementOwner`] and [`AgentPlacementFeed`].

mod checkpoint;
mod constants;
mod lifecycle;
mod placement_owner;
mod projection;

use async_nats::jetstream;
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};

use crate::{TeamHierarchy, authority::Authority, constants::RESOURCE_HIERARCHY};

pub use lifecycle::{
    ApplyError, CatchUpFailure, CheckpointError, ProjectHistoryConfig, ProjectLifecycle, ProjectLifecycleFeed,
    ProjectLifecyclePublisher,
};
pub use placement_owner::{
    AgentPlacementFeed, AgentPlacementOwner, AgentPlacementProjection, PlacementApplyError, PlacementCatchUpFailure,
    PlacementHistoryConfig, PlacementView,
};
pub use projection::ResourceHierarchyProjection;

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
        let key = project_key(tenant, project);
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
        let key = agent_key(tenant, agent);
        Ok(self
            .authority
            .read(&key)
            .await?
            .is_some_and(|entry| entry.value.as_ref() == project.value.as_bytes()))
    }
}

fn project_key(tenant: &TenantId, project: &ProjectId) -> String {
    format!(
        "projects.{}.{}",
        hex::encode(&tenant.value),
        hex::encode(&project.value)
    )
}

fn agent_key(tenant: &TenantId, agent: &AgentId) -> String {
    format!("agents.{}.{}", hex::encode(&tenant.value), hex::encode(&agent.value))
}

/// Exact ids only. Empty, control, and NATS wildcard tokens are refused.
fn exact_id(value: &str) -> bool {
    value.len() <= 128
        && !value.is_empty()
        && value.trim() == value
        && !value.contains(['*', '>'])
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
#[derive(Default)]
struct ObservationGate {
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

#[cfg(test)]
impl ObservationGate {
    async fn pause(&self) {
        self.entered.notify_one();
        self.resume.notified().await;
    }

    async fn wait_until_entered(&self) {
        self.entered.notified().await;
    }

    fn release(&self) {
        self.resume.notify_one();
    }
}

#[cfg(test)]
mod tests;
