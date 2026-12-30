//! Join the ACP owner's Session and the directory owner's Team mapping.

use async_nats::jetstream;
use trogon_team_service::TeamServiceError;

use crate::{
    AcpSessionInventory, PreissuedTeamSessionAssignment, ReadyAttemptPin, TeamDirectory,
    TeamSessionAssignmentPublisher, TrustedTeamSessionRuntime, VerifiedBrokerAccount, VerifiedTeamSessionPlan,
    publisher::SessionOwnerRecord,
};

/// The Session and Team hosts need read access to both independent stores.
pub struct TeamRuntimeInventory {
    sessions: AcpSessionInventory,
    directory: TeamDirectory,
}

#[derive(PartialEq, Eq)]
pub(crate) struct Observation {
    runtime: TrustedTeamSessionRuntime,
    session_revision: u64,
    directory_revision: u64,
}

struct Scope<'a> {
    broker: &'a str,
    agent_revision: u64,
    tenant: &'a str,
    caller: &'a str,
    project: &'a str,
    agent: &'a str,
    namespace: &'a str,
    session: &'a str,
    expires_at_ms: u64,
}

impl TeamRuntimeInventory {
    /// Pin both existing buckets for the lifetime of this host.
    pub async fn open(js: &jetstream::Context) -> Result<Self, TeamServiceError> {
        Ok(Self {
            sessions: AcpSessionInventory::open(js).await?,
            directory: TeamDirectory::open(js).await?,
        })
    }

    /// Resolve an authenticated tenant and caller before issuing an assignment.
    /// The assignment cannot outlive the ACP owner's authorization.
    pub async fn resolve(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        tenant: &str,
        caller: &str,
        expires_at_ms: u64,
    ) -> Result<TrustedTeamSessionRuntime, TeamServiceError> {
        let scope = Scope {
            broker: broker.as_str(),
            agent_revision: plan.agent_revision(),
            tenant,
            caller,
            project: plan.project_id(),
            agent: plan.agent_id(),
            namespace: plan.namespace(),
            session: plan.session_id(),
            expires_at_ms,
        };
        let first = self.read(&scope).await?;
        if self.read(&scope).await? != first {
            return Err(TeamServiceError::Denied);
        }
        Ok(first.runtime)
    }

    /// Confirm a nonexclusive receipt against both runtime owners without writing.
    ///
    /// The assignment must remain unchanged across the ACP and directory reads.
    /// These observations do not replace the host's checks on each authorization.
    pub async fn check_nonexclusive(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        assignments: &TeamSessionAssignmentPublisher,
        expected_revision: std::num::NonZeroU64,
    ) -> Result<PreissuedTeamSessionAssignment, TeamServiceError> {
        let first = assignments.read_nonexclusive(plan, broker, launch).await?;
        if first.revision() != expected_revision.get() {
            return Err(TeamServiceError::Denied);
        }
        let runtime = self
            .resolve(
                plan,
                broker,
                &first.runtime().tenant_id,
                &first.runtime().caller_id,
                first.expires_at_ms(),
            )
            .await?;
        if &runtime != first.runtime() {
            return Err(TeamServiceError::Denied);
        }
        let second = assignments.read_nonexclusive(plan, broker, launch).await?;
        if second != first {
            return Err(TeamServiceError::Denied);
        }
        Ok(second)
    }

    pub(crate) async fn check_binding(&self, owner: &SessionOwnerRecord) -> Result<Observation, TeamServiceError> {
        let pin = owner.assignment.as_ref().ok_or(TeamServiceError::Denied)?;
        let current = self
            .read(&Scope {
                broker: &pin.broker_account,
                agent_revision: owner.agent_revision,
                tenant: &owner.tenant_id,
                caller: &owner.caller_id,
                project: &owner.project_id,
                agent: &owner.agent_id,
                namespace: &pin.namespace,
                session: &owner.session_id,
                expires_at_ms: pin.expires_at_ms,
            })
            .await?;
        let runtime = &current.runtime;
        if runtime.team_id != owner.team_id
            || runtime.collaboration_ref != owner.collaboration_ref
            || runtime.installation_id != owner.installation_id
            || runtime.native_session_id != owner.native_session_id
        {
            return Err(TeamServiceError::Denied);
        }
        Ok(current)
    }

    async fn read(&self, scope: &Scope<'_>) -> Result<Observation, TeamServiceError> {
        let (session, session_revision) = self.sessions.resolve(scope.tenant, scope.caller).await?;
        if session.broker_account != scope.broker
            || session.agent_revision != scope.agent_revision
            || session.project_id != scope.project
            || session.agent_id != scope.agent
            || session.namespace != scope.namespace
            || session.session_id != scope.session
            || scope.expires_at_ms == 0
            || session.expires_at_ms < scope.expires_at_ms
        {
            return Err(TeamServiceError::Denied);
        }
        let (team_id, directory_revision) = self
            .directory
            .resolve(scope.tenant, scope.project, &session.collaboration_ref)
            .await?;
        Ok(Observation {
            session_revision,
            directory_revision,
            runtime: TrustedTeamSessionRuntime {
                tenant_id: session.tenant_id,
                caller_id: session.caller_id,
                team_id,
                collaboration_ref: session.collaboration_ref,
                installation_id: session.installation_id,
                native_session_id: session.native_session_id,
            },
        })
    }
}
