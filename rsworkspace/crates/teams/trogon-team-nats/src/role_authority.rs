//! Trusted Team role assignment grants for anycast claim authorization (ADR 0116).
//!
//! A host-owned policy publisher writes verified effective roles into a protected
//! KV bucket. Claim admission rechecks the live grant, placement, membership and
//! pinned Agent revision. Only the trusted policy owner can add authority.
//! Administrators can reduce or revoke grants through a revision check.

mod delegation;
mod grant;
mod management;
mod offer;
mod plan;
mod record;

use std::num::NonZeroU32;

use async_nats::jetstream::{self, kv};
use trogon_nats::jetstream::{JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate};
use trogon_session_plan::{
    AgentConfigurationArtifactReader, AgentConfigurationArtifactStoreConfig, AgentRevisionHistoryConfig,
    AgentRevisionHistoryError, AgentRevisionReadError, AgentRevisionReader, wire::agent,
};
use trogon_team::{AgentId as PolicyAgentId, RolePolicyScope, RolePolicyStreamId, TeamStreamId, UnixMillis};
use trogon_team_service::{TeamServiceError, replay_team};
use trogonai_proto::teams::{AgentId, ProjectId, TeamId, TeamScope, TenantId};

use crate::{
    LiveTeamHierarchy, RolePolicyApi, RolePolicyDispatchError, RolePolicyJetStreamStore, RolePolicyStoreConfig,
    RolePolicyStoreError, TeamHierarchy, TeamJetStreamStore, TeamStoreConfig, TeamStoreError,
    authority::Authority,
    constants::{TEAM_ROLE_ASSIGNMENTS, VALUE_LIMIT},
};

pub use delegation::{
    DelegationBoundView, DelegationMutation, DelegationView, GrantOperatorDelegation, RevokeOperatorDelegation,
    TeamDelegationApi,
};
pub use grant::TrustedTeamRoleGrant;
pub use management::{ReduceRoleGrant, RevokeRoleGrant, RoleGrantView, TeamRoleGrantApi};
pub use plan::VerifiedTeamRolePlan;
use record::RoleAssignmentRecord;

/// Resolved live role assignment after grant, hierarchy, registry and membership checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleAssignment {
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub agent_id: String,
    pub agent_revision: u64,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub claim_capacity: u64,
    pub expires_at: u64,
}

/// Publishes and revokes role assignments in the protected `TEAM_ROLE_ASSIGNMENTS` bucket.
///
/// Only the trusted host owner constructs and drives this publisher. It is not an
/// unguarded client endpoint.
pub struct TeamRolePublisher {
    store: Authority,
    revisions: AgentRevisionReader,
    artifacts: AgentConfigurationArtifactReader,
}

impl TeamRolePublisher {
    /// Opens the native `TEAM_ROLE_ASSIGNMENTS` bucket and refuses an unsafe KV profile.
    pub async fn open(
        js: &jetstream::Context,
        registry: AgentRevisionHistoryConfig,
        artifacts: AgentConfigurationArtifactStoreConfig,
    ) -> Result<Self, TeamServiceError> {
        Ok(Self {
            store: Authority::open(js, TEAM_ROLE_ASSIGNMENTS).await?,
            revisions: AgentRevisionReader::open(js.clone(), registry)
                .await
                .map_err(revision_open_error)?,
            artifacts: AgentConfigurationArtifactReader::open(js, artifacts)
                .await
                .map_err(|_| TeamServiceError::Unavailable)?,
        })
    }

    async fn active_configuration(
        &self,
        agent_id: &str,
        agent_revision: u64,
    ) -> Result<agent::AgentConfigurationRef, TeamServiceError> {
        let revision = self
            .revisions
            .resolve(agent_id, agent_revision)
            .await
            .map_err(revision_read_error)?;
        revision.require_active().map_err(revision_read_error)?;
        Ok(revision.configuration().clone())
    }

    async fn require_plan_offer(
        &self,
        plan: &impl VerifiedTeamRolePlan,
        desired: &RoleAssignmentRecord,
    ) -> Result<(), TeamServiceError> {
        let configuration = self
            .active_configuration(&desired.agent_id, desired.agent_revision)
            .await?;
        if let Some(expected) = plan.ready_configuration_digest() {
            let digest = configuration
                .configuration_digest
                .as_option()
                .ok_or(TeamServiceError::Denied)?;
            if digest.algorithm != "sha256" || digest.value.as_slice() != expected {
                return Err(TeamServiceError::Denied);
            }
        }
        self.require_offer(&configuration, &desired.capabilities).await
    }

    async fn require_offer(
        &self,
        configuration: &agent::AgentConfigurationRef,
        capabilities: &[String],
    ) -> Result<(), TeamServiceError> {
        if capabilities.is_empty() {
            return Ok(());
        }
        let artifact = self.artifacts.lookup(configuration).await.map_err(offer::read_error)?;
        offer::require_skills(&artifact.configuration_bytes, capabilities)
    }

    /// Create or confirm the Agent's grant. Plan identity fields come only from `plan`.
    pub async fn assign(
        &self,
        plan: &impl VerifiedTeamRolePlan,
        grant: &TrustedTeamRoleGrant,
    ) -> Result<u64, TeamServiceError> {
        grant.validate()?;
        let desired = RoleAssignmentRecord::from_verified(plan, grant)?;
        let key = assignment_key(
            &desired.tenant_id,
            &desired.project_id,
            &desired.team_id,
            &desired.agent_id,
        );
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        self.require_plan_offer(plan, &desired).await?;
        if let Some(current) = self.store.read(&key).await? {
            return confirm(current, &desired);
        }
        // Revision zero excludes deleted keys too. KV create would silently
        // resurrect a revoked grant under a retained key history.
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(revision),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                let current = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
                confirm(current, &desired)
            }
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Rotate an existing grant for the same pinned Agent. A delayed policy
    /// update cannot overwrite another revision or revive a revoked grant.
    pub async fn replace(
        &self,
        plan: &impl VerifiedTeamRolePlan,
        prior: &TrustedTeamRoleGrant,
        next: &TrustedTeamRoleGrant,
        expected_revision: u64,
    ) -> Result<u64, TeamServiceError> {
        if expected_revision == 0 || prior.tenant_id != next.tenant_id || prior.team_id != next.team_id {
            return Err(TeamServiceError::InvalidInput);
        }
        let expected = RoleAssignmentRecord::from_verified(plan, prior)?;
        let desired = RoleAssignmentRecord::from_verified(plan, next)?;
        let key = assignment_key(
            &expected.tenant_id,
            &expected.project_id,
            &expected.team_id,
            &expected.agent_id,
        );
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != expected_revision || RoleAssignmentRecord::parse(&current.value)? != expected {
            return Err(TeamServiceError::Conflict);
        }
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        self.require_plan_offer(plan, &desired).await?;
        JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), expected_revision)
            .await
            .map_err(|error| match error.kind() {
                kv::UpdateErrorKind::WrongLastRevision => TeamServiceError::Conflict,
                _ => TeamServiceError::Unavailable,
            })
    }

    /// Remove the grant only when the observed record still matches and the revision holds.
    pub async fn revoke(
        &self,
        plan: &impl VerifiedTeamRolePlan,
        grant: &TrustedTeamRoleGrant,
        expected_revision: u64,
    ) -> Result<(), TeamServiceError> {
        grant.validate()?;
        if expected_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let expected = RoleAssignmentRecord::from_verified(plan, grant)?;
        let key = assignment_key(
            &expected.tenant_id,
            &expected.project_id,
            &expected.team_id,
            &expected.agent_id,
        );
        let Some(current) = self.store.read(&key).await? else {
            return Err(TeamServiceError::NotFound);
        };
        if current.revision != expected_revision || RoleAssignmentRecord::parse(&current.value)? != expected {
            return Err(TeamServiceError::Conflict);
        }
        match JetStreamKeyValueDeleteExpectRevision::delete_expect_revision(
            self.store.bucket(),
            &key,
            Some(expected_revision),
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }
}

/// Resolves a caller's live Team role assignment from protected TEAM_ROLE_ASSIGNMENTS.
pub struct ManagedRoleAccess {
    tenant: TenantId,
    project: ProjectId,
    grants: TeamRolePublisher,
    hierarchy: LiveTeamHierarchy,
    store: TeamJetStreamStore,
    /// Opt-in independent ceiling. Absent keeps the historical Work path.
    role_policy: Option<RolePolicyApi<RolePolicyJetStreamStore>>,
}

impl ManagedRoleAccess {
    pub async fn open(
        js: jetstream::Context,
        tenant: TenantId,
        project: ProjectId,
        registry: AgentRevisionHistoryConfig,
        artifacts: AgentConfigurationArtifactStoreConfig,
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
        Ok(Self {
            tenant,
            project,
            grants: TeamRolePublisher::open(&js, registry, artifacts).await?,
            hierarchy,
            store,
            role_policy: None,
        })
    }

    /// Bound every Work resolution by a live independent role-policy grant.
    ///
    /// Administrators still inspect and revoke the stored TEAM_ROLE_ASSIGNMENTS
    /// record through [`TeamRoleGrantApi`] without consulting this ceiling.
    pub async fn require_role_policy(
        &mut self,
        js: &jetstream::Context,
        capacity: NonZeroU32,
    ) -> Result<(), TeamServiceError> {
        if self.role_policy.is_some() {
            return Ok(());
        }
        let config = RolePolicyStoreConfig::new(self.tenant.clone(), capacity).map_err(policy_store_error)?;
        let store = RolePolicyJetStreamStore::open(js.clone(), &config)
            .await
            .map_err(policy_store_error)?;
        self.role_policy = Some(RolePolicyApi::new(store));
        Ok(())
    }

    /// True after [`Self::require_role_policy`] opened the independent store.
    pub fn role_policy_enabled(&self) -> bool {
        self.role_policy.is_some()
    }

    /// Recheck membership, placement and pinned skills before mutating a policy grant.
    ///
    /// A stored raw assignment that fails standing or skill checks must not be
    /// unlocked by an operator grant. Missing raw assignments are allowed: the
    /// grant alone never authorizes Work.
    async fn prepare_operator_grant(
        &self,
        team_id: &str,
        agent_id: &str,
        agent_revision: u64,
        capabilities: &[String],
    ) -> Result<(), TeamServiceError> {
        if team_id.is_empty() || agent_id.is_empty() || agent_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let configuration = self.check_agent(team_id, agent_id, agent_revision).await?;
        self.grants.require_offer(&configuration, capabilities).await?;
        match self.stored_grant(team_id, agent_id).await {
            Ok((_, raw)) if raw.agent_revision != agent_revision => Err(TeamServiceError::Conflict),
            Ok((_, raw)) => {
                // Stale overbroad raw grants stay unusable until TeamRoleService
                // repairs them; refuse to unlock them through policy alone.
                self.grants.require_offer(&configuration, &raw.capabilities).await
            }
            Err(TeamServiceError::NotFound) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Recheck the trusted grant, placement, pinned revision and membership.
    pub async fn resolve(&self, team_id: &str, agent_id: &str, now: u64) -> Result<RoleAssignment, TeamServiceError> {
        let (entry, record) = self.load(team_id, agent_id, now).await?;
        let configuration = self.recheck_standing(&record).await?;
        // Administrators can still inspect and narrow an obsolete grant.
        // Work admission must reject the entire overbroad grant.
        self.grants.require_offer(&configuration, &record.capabilities).await?;
        let effective = self.effective_assignment(record, now).await?;
        // Fence the original assignment after all remote authority reads, including policy replay.
        let key = assignment_key(&self.tenant.value, &self.project.value, team_id, agent_id);
        if self.grants.store.read(&key).await?.map(|e| e.revision) != Some(entry.revision) {
            return Err(TeamServiceError::Denied);
        }
        Ok(effective)
    }

    async fn effective_assignment(
        &self,
        mut record: RoleAssignmentRecord,
        now: u64,
    ) -> Result<RoleAssignment, TeamServiceError> {
        if let Some(policy) = &self.role_policy {
            let grant = policy
                .active_grant(&policy_stream(&record)?, UnixMillis::new(now))
                .await
                .map_err(policy_error)?
                .ok_or(TeamServiceError::Denied)?;
            record
                .roles
                .retain(|role| grant.roles.iter().any(|allowed| allowed.as_str() == role));
            if record.roles.is_empty() {
                return Err(TeamServiceError::Denied);
            }
            record
                .capabilities
                .retain(|capability| grant.capabilities.iter().any(|allowed| allowed.as_str() == capability));
            record.claim_capacity = record.claim_capacity.min(grant.claim_capacity.get());
            record.expires_at = record.expires_at.min(grant.expires_at.get());
        }
        Ok(RoleAssignment {
            tenant_id: record.tenant_id,
            project_id: record.project_id,
            team_id: record.team_id,
            agent_id: record.agent_id,
            agent_revision: record.agent_revision,
            roles: record.roles,
            capabilities: record.capabilities,
            claim_capacity: record.claim_capacity,
            expires_at: record.expires_at,
        })
    }

    /// Authorize one claim against the live grant. Denies missing, stale, wrong scope or role.
    pub async fn authorize(
        &self,
        team_id: &str,
        agent_id: &str,
        role: &str,
        claim_budget: u64,
        now: u64,
    ) -> Result<RoleAssignment, TeamServiceError> {
        if role.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        let assignment = self.resolve(team_id, agent_id, now).await?;
        if !assignment.roles.iter().any(|held| held == role) {
            return Err(TeamServiceError::Denied);
        }
        if claim_budget > assignment.claim_capacity {
            return Err(TeamServiceError::Denied);
        }
        Ok(assignment)
    }

    async fn load(
        &self,
        team_id: &str,
        agent_id: &str,
        now: u64,
    ) -> Result<(kv::Entry, RoleAssignmentRecord), TeamServiceError> {
        let (entry, record) = self
            .stored_grant(team_id, agent_id)
            .await
            .map_err(|error| match error {
                TeamServiceError::NotFound => TeamServiceError::Denied,
                other => other,
            })?;
        if record.expires_at <= now {
            return Err(TeamServiceError::Denied);
        }
        Ok((entry, record))
    }

    async fn stored_grant(
        &self,
        team_id: &str,
        agent_id: &str,
    ) -> Result<(kv::Entry, RoleAssignmentRecord), TeamServiceError> {
        if team_id.is_empty() || agent_id.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = assignment_key(&self.tenant.value, &self.project.value, team_id, agent_id);
        let entry = self.grants.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        let record = RoleAssignmentRecord::parse(&entry.value)?;
        if record.tenant_id != self.tenant.value
            || record.project_id != self.project.value
            || record.team_id != team_id
            || record.agent_id != agent_id
        {
            return Err(TeamServiceError::Denied);
        }
        Ok((entry, record))
    }

    async fn recheck_standing(
        &self,
        record: &RoleAssignmentRecord,
    ) -> Result<agent::AgentConfigurationRef, TeamServiceError> {
        self.check_agent(&record.team_id, &record.agent_id, record.agent_revision)
            .await
    }

    async fn check_agent(
        &self,
        team_id: &str,
        agent_id: &str,
        agent_revision: u64,
    ) -> Result<agent::AgentConfigurationRef, TeamServiceError> {
        if !self.hierarchy.project_is_live(&self.tenant, &self.project).await? {
            return Err(TeamServiceError::Denied);
        }
        let agent = AgentId {
            value: agent_id.to_owned(),
        };
        if !self
            .hierarchy
            .agent_belongs_to_project(&self.tenant, &self.project, &agent)
            .await?
        {
            return Err(TeamServiceError::Denied);
        }
        let stream = TeamStreamId::try_from(TeamScope {
            tenant_id: self.tenant.clone().into(),
            project_id: self.project.clone().into(),
            team_id: TeamId {
                value: Some(team_id.to_owned()),
            }
            .into(),
        })
        .map_err(|_| TeamServiceError::InvalidInput)?;
        let team = replay_team(&self.store, &stream).await?;
        if !team.member_ids.iter().any(|member| member.value == agent_id) {
            return Err(TeamServiceError::Denied);
        }
        self.grants.active_configuration(agent_id, agent_revision).await
    }
}

fn confirm(current: kv::Entry, desired: &RoleAssignmentRecord) -> Result<u64, TeamServiceError> {
    if &RoleAssignmentRecord::parse(&current.value)? != desired {
        return Err(TeamServiceError::Denied);
    }
    Ok(current.revision)
}

pub(crate) fn assignment_key(tenant: &str, project: &str, team: &str, agent: &str) -> String {
    format!(
        "{}.{}.{}.{}",
        hex::encode(tenant),
        hex::encode(project),
        hex::encode(team),
        hex::encode(agent)
    )
}

fn store_error(error: TeamStoreError) -> TeamServiceError {
    match error {
        TeamStoreError::EmptyTenant | TeamStoreError::Scope(_) => TeamServiceError::InvalidInput,
        _ => TeamServiceError::Unavailable,
    }
}

fn policy_stream(record: &RoleAssignmentRecord) -> Result<RolePolicyStreamId, TeamServiceError> {
    let agent = PolicyAgentId::new(record.agent_id.clone()).map_err(|_| TeamServiceError::Denied)?;
    let scope = RolePolicyScope::new(
        record.tenant_id.clone(),
        record.project_id.clone(),
        record.team_id.clone(),
        agent,
        record.agent_revision,
    )
    .map_err(|_| TeamServiceError::Denied)?;
    RolePolicyStreamId::try_from(scope).map_err(|_| TeamServiceError::Denied)
}

fn policy_store_error(error: RolePolicyStoreError) -> TeamServiceError {
    match error {
        RolePolicyStoreError::EmptyTenant | RolePolicyStoreError::Scope(_) => TeamServiceError::InvalidInput,
        _ => TeamServiceError::Unavailable,
    }
}

fn policy_error(error: RolePolicyDispatchError) -> TeamServiceError {
    match error {
        RolePolicyDispatchError::Unavailable => TeamServiceError::Unavailable,
        RolePolicyDispatchError::Decide(_)
        | RolePolicyDispatchError::Conflict
        | RolePolicyDispatchError::HistoryLimit
        | RolePolicyDispatchError::InvalidHistory => TeamServiceError::Denied,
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
