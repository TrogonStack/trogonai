use std::future::Future;

use trogon_decider_runtime::{CommandPrincipal, StreamAppend, StreamRead};
use trogon_team::TeamStreamId;
use trogonai_proto::teams::{AgentId, AgentLifecycle, ProjectId, TeamScope, TenantId};

use crate::TeamServiceError;

/// The transport constructs this only from authenticated connection or subject data.
#[derive(Clone, Debug)]
pub struct TeamCaller {
    tenant: TenantId,
    principal: CommandPrincipal,
}

impl TeamCaller {
    pub fn new(tenant: TenantId, principal: CommandPrincipal) -> Self {
        Self { tenant, principal }
    }

    pub fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    pub fn principal(&self) -> &CommandPrincipal {
        &self.principal
    }
}

/// The tenant must be the one enforced by the store's subject resolver.
pub trait ScopedTeamStore: StreamRead<TeamStreamId> + StreamAppend<TeamStreamId> {
    fn tenant(&self) -> &TenantId;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TeamOperation<'a> {
    Create,
    ManageHandoffs,
    ManageChannels,
    ManageWork,
    ManageRoles,
    ParticipateInChannels,
    Get,
    Add(&'a AgentId),
    Remove(&'a AgentId),
}

/// Validate current Project placement and actor rights, including permission
/// to assign the selected Agent. No team history has been read at this point.
pub trait TeamPolicy: Send + Sync {
    fn authorize(
        &self,
        principal: &CommandPrincipal,
        scope: &TeamScope,
        operation: TeamOperation<'_>,
    ) -> impl Future<Output = Result<(), TeamServiceError>> + Send;
}

/// Resolve only Agents belonging to the authorized project. Missing or
/// inaccessible records must never confer membership.
pub trait AgentDirectory: Send + Sync {
    fn lifecycle(
        &self,
        tenant: &TenantId,
        project: &ProjectId,
        agent: &AgentId,
    ) -> impl Future<Output = Result<AgentLifecycle, TeamServiceError>> + Send;
}
