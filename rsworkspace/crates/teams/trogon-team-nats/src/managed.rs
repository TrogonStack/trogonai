//! Trusted managed Session binding for Team access (ADR 0116).

use std::{num::NonZeroU32, sync::OnceLock};

use async_nats::jetstream;

use trogon_session_plan::{
    AgentRevisionHistoryConfig, AgentRevisionHistoryError, AgentRevisionReadError, AgentRevisionReader,
    wire::agent::AgentConfigurationRef,
};
use trogon_team::TeamStreamId;
use trogon_team_service::{TeamServiceError, replay_team};
use trogonai_proto::teams::{AgentId, ProjectId, TeamId, TeamScope, TenantId};

use crate::publisher::TeamSessionAssignmentPublisher;
use crate::publisher::{SessionOwnerRecord as SessionOwner, binding_key};
use crate::{
    LiveTeamHierarchy, TeamHierarchy, TeamJetStreamStore, TeamStoreConfig, TeamStoreError, authority::Authority,
    constants::TEAM_SESSIONS,
};

/// Resolved managed Session after live hierarchy, registry and membership checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedSession {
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

/// Resolves a caller's managed Team Session from protected TEAM_SESSIONS.
pub struct ManagedTeamAccess {
    tenant: TenantId,
    project: ProjectId,
    js: jetstream::Context,
    sessions: Authority,
    hierarchy: LiveTeamHierarchy,
    store: TeamJetStreamStore,
    revisions: AgentRevisionReader,
    require_session_assignments: bool,
    inventory: OnceLock<TeamSessionAssignmentPublisher>,
    runtime: Option<crate::TeamRuntimeInventory>,
}

impl ManagedTeamAccess {
    pub async fn open(
        js: jetstream::Context,
        tenant: TenantId,
        project: ProjectId,
        registry: AgentRevisionHistoryConfig,
        capacity: NonZeroU32,
    ) -> Result<Self, TeamServiceError> {
        if tenant.value.is_empty() || project.value.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        let config = TeamStoreConfig::new(tenant.clone(), capacity).map_err(store_error)?;
        let store = TeamJetStreamStore::open(js.clone(), &config)
            .await
            .map_err(store_error)?;
        let hierarchy = LiveTeamHierarchy::open(&js, tenant.clone(), project.clone()).await?;
        let revisions = AgentRevisionReader::open(js.clone(), registry)
            .await
            .map_err(revision_open_error)?;
        Ok(Self {
            tenant,
            project,
            sessions: Authority::open(&js, TEAM_SESSIONS).await?,
            hierarchy,
            store,
            revisions,
            js,
            require_session_assignments: false,
            inventory: OnceLock::new(),
            runtime: None,
        })
    }

    /// Deny unpinned legacy v1 Session owners during resolve.
    pub fn with_required_session_assignments(mut self) -> Self {
        self.require_session_assignments = true;
        self
    }

    /// Require both the assignment and the independent ACP and Team records.
    /// A deployment opting in must provision all three stores before startup.
    pub async fn with_required_runtime_inventory(mut self) -> Result<Self, TeamServiceError> {
        self.require_session_assignments = true;
        self.inventory().await?;
        self.runtime = Some(crate::TeamRuntimeInventory::open(&self.js).await?);
        Ok(self)
    }

    pub fn requires_runtime_inventory(&self) -> bool {
        self.runtime.is_some()
    }

    // Legacy deployments may not have an inventory. Pin the bucket on first
    // use so a replacement cannot replay a revoked assignment at the same
    // revision. Only the handle is shared. Each check still reads the leader.
    async fn inventory(&self) -> Result<&TeamSessionAssignmentPublisher, TeamServiceError> {
        if let Some(inventory) = self.inventory.get() {
            return Ok(inventory);
        }
        let opened = TeamSessionAssignmentPublisher::open(&self.js).await?;
        Ok(self.inventory.get_or_init(|| opened))
    }

    /// Recheck the trusted Session binding, placement, pinned revision and membership.
    ///
    /// Version 2 bindings also recheck the live assignment revision and content.
    /// Version 1 stays available when the assignment bucket is absent, unless
    /// [`Self::with_required_session_assignments`] is enabled.
    pub async fn resolve(&self, caller: &str) -> Result<ManagedSession, TeamServiceError> {
        if caller.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = binding_key(&self.tenant.value, caller);
        let entry = self.sessions.read(&key).await?.ok_or(TeamServiceError::Denied)?;
        let owner = SessionOwner::parse(&entry.value)?;
        if owner.caller_id != caller {
            return Err(TeamServiceError::Denied);
        }
        if owner.tenant_id != self.tenant.value || owner.project_id != self.project.value {
            return Err(TeamServiceError::Denied);
        }
        if self.require_session_assignments && owner.assignment.is_none() {
            return Err(TeamServiceError::Denied);
        }
        let assignments = if owner.assignment.is_some() {
            let inventory = self.inventory().await?;
            inventory.check_binding(&owner).await?;
            Some(inventory)
        } else {
            None
        };
        let observed = match &self.runtime {
            Some(runtime) => Some((runtime, runtime.check_binding(&owner).await?)),
            None => None,
        };
        if !self.hierarchy.project_is_live(&self.tenant, &self.project).await? {
            return Err(TeamServiceError::Denied);
        }
        let agent = AgentId {
            value: owner.agent_id.clone(),
        };
        if !self
            .hierarchy
            .agent_belongs_to_project(&self.tenant, &self.project, &agent)
            .await?
        {
            return Err(TeamServiceError::Denied);
        }
        let revision = self
            .revisions
            .resolve(&owner.agent_id, owner.agent_revision)
            .await
            .map_err(revision_read_error)?;
        revision.require_active().map_err(revision_read_error)?;
        if let Some(pin) = &owner.assignment
            && !matches_live_configuration(&pin.configuration_digest, revision.configuration())
        {
            return Err(TeamServiceError::Denied);
        }
        let stream = TeamStreamId::try_from(TeamScope {
            tenant_id: self.tenant.clone().into(),
            project_id: self.project.clone().into(),
            team_id: TeamId {
                value: Some(owner.team_id.clone()),
            }
            .into(),
        })
        .map_err(|_| TeamServiceError::InvalidInput)?;
        let team = replay_team(&self.store, &stream).await?;
        if !team.member_ids.iter().any(|member| member.value == owner.agent_id) {
            return Err(TeamServiceError::Denied);
        }
        // Revocation during the registry and membership reads must take effect too.
        if self.sessions.read(&key).await?.map(|e| e.revision) != Some(entry.revision) {
            return Err(TeamServiceError::Denied);
        }
        if let Some(inventory) = assignments {
            inventory.check_binding(&owner).await?;
        }
        if let Some((runtime, before)) = observed
            && runtime.check_binding(&owner).await? != before
        {
            return Err(TeamServiceError::Denied);
        }
        Ok(ManagedSession {
            tenant_id: owner.tenant_id,
            project_id: owner.project_id,
            team_id: owner.team_id,
            agent_id: owner.agent_id,
            session_id: owner.session_id,
            agent_revision: owner.agent_revision,
            collaboration_ref: owner.collaboration_ref,
            installation_id: owner.installation_id,
            native_session_id: owner.native_session_id,
            caller_id: owner.caller_id,
        })
    }
}

fn matches_live_configuration(pinned_hex: &str, configuration: &AgentConfigurationRef) -> bool {
    let Some(digest) = configuration.configuration_digest.as_option() else {
        return false;
    };
    digest.algorithm == "sha256" && hex::encode(&digest.value) == pinned_hex
}

fn store_error(error: TeamStoreError) -> TeamServiceError {
    match error {
        TeamStoreError::EmptyTenant | TeamStoreError::Scope(_) => TeamServiceError::InvalidInput,
        _ => TeamServiceError::Unavailable,
    }
}

fn revision_open_error(error: AgentRevisionReadError) -> TeamServiceError {
    match error {
        AgentRevisionReadError::History(AgentRevisionHistoryError::InvalidConfig) => TeamServiceError::InvalidInput,
        _ => TeamServiceError::Unavailable,
    }
}

fn revision_read_error(error: AgentRevisionReadError) -> TeamServiceError {
    match error {
        AgentRevisionReadError::LifecycleNotActive
        | AgentRevisionReadError::MissingHistory
        | AgentRevisionReadError::RevisionNotFound => TeamServiceError::AgentUnavailable,
        AgentRevisionReadError::InvalidReference
        | AgentRevisionReadError::History(AgentRevisionHistoryError::InvalidAgentId) => TeamServiceError::InvalidInput,
        _ => TeamServiceError::Unavailable,
    }
}

#[cfg(test)]
mod tests;
