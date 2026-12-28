use std::future::Future;

use async_nats::jetstream;
use trogon_decider_runtime::{CommandPrincipal, PrincipalKind};
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_team_service::{TeamOperation, TeamPolicy, TeamServiceError};
use trogonai_proto::teams::{AgentId, ProjectId, TeamScope, TenantId};

use crate::authority::Authority;

/// Resolve current placement from the hierarchy authority. Creation-time
/// parents cannot establish whether a Project or Agent has since moved.
pub trait TeamHierarchy: Send + Sync {
    fn project_is_live(
        &self,
        tenant: &TenantId,
        project: &ProjectId,
    ) -> impl Future<Output = Result<bool, TeamServiceError>> + Send;

    fn agent_belongs_to_project(
        &self,
        tenant: &TenantId,
        project: &ProjectId,
        agent: &AgentId,
    ) -> impl Future<Output = Result<bool, TeamServiceError>> + Send;
}

/// Project members can read. Only administrators can change the roster.
/// The host must supply the tenant's own membership account (ADR 0120).
pub struct ProjectTeamPolicy<H> {
    tenant: TenantId,
    memberships: Authority,
    hierarchy: H,
}

impl<H: TeamHierarchy> ProjectTeamPolicy<H> {
    pub async fn open(tenant: TenantId, account: &jetstream::Context, hierarchy: H) -> Result<Self, TeamServiceError> {
        if tenant.value.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        let memberships = Authority::open(account, PROJECT_MEMBERSHIP_BUCKET).await?;
        Ok(Self {
            tenant,
            memberships,
            hierarchy,
        })
    }
}

impl<H: TeamHierarchy> TeamPolicy for ProjectTeamPolicy<H> {
    async fn authorize(
        &self,
        principal: &CommandPrincipal,
        scope: &TeamScope,
        operation: TeamOperation<'_>,
    ) -> Result<(), TeamServiceError> {
        if principal.kind() != PrincipalKind::Person || scope.tenant_id.as_option() != Some(&self.tenant) {
            return Err(TeamServiceError::Denied);
        }
        let project = scope.project_id.as_option().ok_or(TeamServiceError::Denied)?;
        if !self.hierarchy.project_is_live(&self.tenant, project).await? {
            return Err(TeamServiceError::Denied);
        }
        let key = membership_key_for(&project.value, principal.id().as_str());
        let role = self
            .memberships
            .read(&key)
            .await?
            .and_then(|entry| ProjectRole::from_bucket_value(&entry.value))
            .ok_or(TeamServiceError::Denied)?;
        if matches!(operation, TeamOperation::Get | TeamOperation::ParticipateInChannels) {
            return Ok(());
        }
        if !role.is_administrator() {
            return Err(TeamServiceError::Denied);
        }
        if let TeamOperation::Add(agent) = operation
            && !self
                .hierarchy
                .agent_belongs_to_project(&self.tenant, project, agent)
                .await?
        {
            return Err(TeamServiceError::Denied);
        }
        Ok(())
    }
}
