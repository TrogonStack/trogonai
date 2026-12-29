mod automatic;
mod delegation;
mod recipient;
mod scheduler;
#[cfg(test)]
pub(crate) use automatic::automatic_task_id;
mod roles;
mod usage;

use std::collections::BTreeSet;
use std::num::NonZeroU32;

use super::{Host, job, work};
use crate::Membership;
use async_nats::jetstream;
use buffa::Message;
use scheduler::PendingRoleScheduler;
use trogon_decider_runtime::{Headers, PrincipalKind};
use trogon_peer::TrustedPeerOwner;
use trogon_session_plan::{AgentConfigurationArtifactStoreConfig, AgentRevisionHistoryConfig};
use trogon_team::TeamStreamId;
use trogon_team_nats::{
    ManagedRoleAccess, TeamJetStreamStore, TeamStoreConfig, WorkApi, WorkJetStreamStore, WorkStoreConfig, WorkflowApi,
    WorkflowJetStreamStore, WorkflowStoreConfig,
};
use trogon_team_service::{TeamCaller, TeamOperation, TeamPolicy, TeamServiceError as Error, replay_team};
use trogonai_proto::teams::{self as wire, GetTeamRequest, TeamId, TeamScope, TenantId};

pub(super) struct Coordination {
    // One active host owns this tenant. Serialize increases and extensions
    // across task streams. Only retained Work events carry reservations.
    pub(super) admission: tokio::sync::Mutex<()>,
    // A polling Console must not queue full Work replays behind other readers.
    reservation_observation: tokio::sync::Mutex<()>,
    pub(super) pending: trogon_team_nats::PendingRoleRequests,
    /// Disposable per-process fairness state for pending role reconcile.
    pub(super) pending_scheduler: std::sync::Mutex<PendingRoleScheduler>,
    private_offers: Option<trogon_team_nats::PrivateOfferPolicies>,
    limits: Option<trogon_team_nats::WorkLimits>,
    pub(super) direct_limits: bool,
    pub(super) handoff_limits: bool,
    roles: ManagedRoleAccess,
    manages_roles: bool,
    tasks: WorkApi<WorkJetStreamStore>,
    jobs: WorkflowApi<WorkflowJetStreamStore>,
    roster: TeamJetStreamStore,
}

impl Coordination {
    pub(super) async fn limit(&self, team: &str) -> Result<Option<trogon_team_nats::WorkLimit>, Error> {
        match &self.limits {
            Some(authority) => authority.resolve(team, now_ms()?).await.map(Some),
            None => Ok(None),
        }
    }
}

impl Host {
    pub(super) async fn without_work_offers(&self, team: &str, ids: BTreeSet<String>) -> BTreeSet<String> {
        // A previous host may have issued Work. Withhold the action when
        // Work is disabled or the scan is incomplete, without hiding history.
        let Some(owner) = &self.coordination else {
            return BTreeSet::new();
        };
        owner
            .tasks
            .without_offers(&self.project.value, team, ids, super::constants::RESERVATION_SCAN_LIMIT)
            .await
            .unwrap_or_default()
    }

    pub(crate) async fn with_work(
        mut self,
        js: jetstream::Context,
        registry: AgentRevisionHistoryConfig,
        artifacts: AgentConfigurationArtifactStoreConfig,
        capacity: NonZeroU32,
        manages_roles: bool,
    ) -> anyhow::Result<Self> {
        let tenant = TenantId {
            value: self.tenant.as_str().into(),
        };
        let roles = ManagedRoleAccess::open(
            js.clone(),
            tenant.clone(),
            self.project.clone(),
            registry,
            artifacts,
            capacity,
        )
        .await?;
        let tasks =
            WorkApi::new(WorkJetStreamStore::open(js.clone(), &WorkStoreConfig::new(tenant.clone(), capacity)?).await?);
        let jobs = WorkflowApi::new(
            WorkflowJetStreamStore::open(js.clone(), &WorkflowStoreConfig::new(tenant.clone(), capacity)?).await?,
        );
        let pending = trogon_team_nats::PendingRoleRequests::open(js.clone(), &tenant.value, capacity).await?;
        let roster = TeamJetStreamStore::open(js, &TeamStoreConfig::new(tenant, capacity)?).await?;
        self.coordination = Some(Coordination {
            admission: tokio::sync::Mutex::new(()),
            reservation_observation: tokio::sync::Mutex::new(()),
            roles,
            manages_roles,
            private_offers: None,
            limits: None,
            direct_limits: false,
            handoff_limits: false,
            pending,
            // Restart starts with a clean cursor and no terminal hints.
            pending_scheduler: std::sync::Mutex::new(PendingRoleScheduler::default()),
            tasks,
            jobs,
            roster,
        });
        Ok(self)
    }

    /// Require a live independent role-policy grant on managed Work resolution.
    pub(crate) async fn with_role_policy(
        mut self,
        js: jetstream::Context,
        capacity: NonZeroU32,
    ) -> anyhow::Result<Self> {
        let owner = self.coordination.as_mut().ok_or(Error::NotFound)?;
        owner.roles.require_role_policy(&js, capacity).await?;
        Ok(self)
    }

    pub(crate) async fn with_work_limits(mut self, js: jetstream::Context) -> anyhow::Result<Self> {
        let owner = self.coordination.as_mut().ok_or(Error::NotFound)?;
        let tenant = TenantId {
            value: self.tenant.as_str().into(),
        };
        owner.limits = Some(trogon_team_nats::WorkLimits::open(&js, tenant, self.project.clone()).await?);
        Ok(self)
    }

    pub(crate) fn with_direct_limits(mut self) -> Result<Self, Error> {
        let owner = self
            .coordination
            .as_mut()
            .filter(|owner| owner.limits.is_some())
            .ok_or(Error::InvalidInput)?;
        owner.direct_limits = true;
        Ok(self)
    }

    pub(crate) fn with_handoff_limits(mut self) -> Result<Self, Error> {
        let owner = self
            .coordination
            .as_mut()
            .filter(|owner| owner.limits.is_some())
            .ok_or(Error::InvalidInput)?;
        owner.handoff_limits = true;
        Ok(self)
    }

    pub(crate) fn manages_roles(&self) -> bool {
        self.coordination.as_ref().is_some_and(|owner| owner.manages_roles)
    }

    /// Role administration plus an independent role-policy store.
    pub(crate) fn manages_delegations(&self) -> bool {
        self.coordination
            .as_ref()
            .is_some_and(|owner| owner.manages_roles && owner.roles.role_policy_enabled())
    }

    pub(crate) fn work_enabled(&self) -> bool {
        self.coordination.is_some()
    }
}

// Audit metadata stays on protected events. A Work or Job response
// never reveals the Console principal or the Session credential.
fn audit(kind: PrincipalKind, id: &str) -> Result<Headers, Error> {
    Headers::from_entries([("actor-kind", kind.as_str()), ("actor-id", id)]).map_err(|_| Error::Denied)
}

pub(super) fn now_ms() -> Result<u64, Error> {
    chrono::Utc::now()
        .timestamp_millis()
        .try_into()
        .map_err(|_| Error::Unavailable)
}

macro_rules! query {
    ($body:ident,$request:ident) => {{
        let request = wire::$request::decode_from_slice($body).map_err(|_| Error::InvalidInput)?;
        GetTeamRequest {
            project_id: request.project_id,
            team_id: request.team_id,
        }
    }};
}

impl Host {
    pub(crate) async fn person_work(
        &self,
        service: &Membership,
        caller: &TeamCaller,
        method: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let owner = self.coordination.as_ref().ok_or(Error::NotFound)?;
        let query = match method {
            "GetWork" => query!(body, GetWorkRequest),
            "OfferWork" => query!(body, OfferWorkRequest),
            "OfferPrivateWork" => {
                let request = wire::OfferPrivateWorkRequest::decode_from_slice(body)
                    .map_err(|_| Error::InvalidInput)?
                    .offer
                    .into_option()
                    .ok_or(Error::InvalidInput)?;
                GetTeamRequest {
                    project_id: request.project_id,
                    team_id: request.team_id,
                }
            }
            "CancelWork" => query!(body, CancelWorkRequest),
            "OpenJob" => query!(body, OpenJobRequest),
            "GetJob" => query!(body, GetJobRequest),
            "CancelJob" => query!(body, CancelJobRequest),
            _ => return Err(Error::NotFound),
        };
        if query.project_id.as_option() != Some(&self.project) {
            return Err(Error::Denied);
        }
        let roster = service.get_team(caller, query).await?.team;
        let scope = roster.scope.as_option().ok_or(Error::InvalidHistory)?;
        let team = scope.team_id.value.as_deref().ok_or(Error::InvalidHistory)?;
        self.administrators
            .authorize(caller.principal(), scope, TeamOperation::ManageWork)
            .await?;
        let actor = caller.principal();
        let headers = audit(actor.kind(), actor.id().as_str())?;
        let response = match method {
            "OpenJob" | "GetJob" | "CancelJob" => {
                let members = roster
                    .member_ids
                    .iter()
                    .map(|agent| agent.value.clone())
                    .collect::<Vec<_>>();
                job::dispatch(
                    &owner.jobs.clone().with_headers(headers),
                    job::Context {
                        project: &self.project,
                        team,
                        tenant: self.tenant.as_str(),
                        agent: None,
                        members: &members,
                    },
                    method,
                    body,
                )
                .await?
            }
            _ => {
                let context = work::Context::admin(self.tenant.as_str(), &self.project, team, now_ms()?);
                let api = owner.tasks.clone().with_headers(headers);
                if method == "OfferPrivateWork" {
                    work::offer_private(self, &api, &context, body, self.automatic_offers()).await?
                } else {
                    // Serialize all manual offers with the scheduler and retirement scans.
                    let _gate = if method == "OfferWork" {
                        Some(self.preparation.write().await)
                    } else {
                        None
                    };
                    work::dispatch(&api, &context, method, body).await?
                }
            }
        };
        self.administrators
            .authorize(caller.principal(), scope, TeamOperation::ManageWork)
            .await?;
        Ok(response)
    }

    pub(super) async fn agent_job(
        &self,
        caller: &TrustedPeerOwner,
        method: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let owner = self.coordination.as_ref().ok_or(Error::NotFound)?;
        if body.len() > 64 * 1024 {
            return Err(Error::InvalidInput);
        }
        let binding = self.enrolled_binding(caller).await?;
        let stream = TeamStreamId::try_from(TeamScope {
            tenant_id: TenantId {
                value: self.tenant.as_str().into(),
            }
            .into(),
            project_id: self.project.clone().into(),
            team_id: TeamId {
                value: Some(binding.team.clone()),
            }
            .into(),
        })
        .map_err(|_| Error::Denied)?;
        let roster = replay_team(&owner.roster, &stream).await?;
        let members = roster
            .member_ids
            .into_iter()
            .map(|agent| agent.value)
            .collect::<Vec<_>>();
        let reply = job::dispatch(
            &owner
                .jobs
                .clone()
                .with_headers(audit(PrincipalKind::Agent, &binding.agent)?),
            job::Context {
                project: &self.project,
                team: &binding.team,
                tenant: self.tenant.as_str(),
                agent: Some(&binding.agent),
                members: &members,
            },
            method,
            body,
        )
        .await?;
        if self.enrolled_binding(caller).await? != binding {
            return Err(Error::Denied);
        }
        Ok(reply)
    }

    pub(super) async fn agent_work(
        &self,
        caller: &TrustedPeerOwner,
        method: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let owner = self.coordination.as_ref().ok_or(Error::NotFound)?;
        if body.len() > 64 * 1024 {
            return Err(Error::InvalidInput);
        }
        let member = self.enrolled_member(caller).await?;
        let binding = &member.binding;
        let admitting = matches!(method, "ClaimWork" | "ClaimPrivateWork" | "RenewWork");
        // Finish an in-flight completion before a later scan can see its
        // reservation expire without seeing the completed units.
        let _admission = if admitting || (owner.limits.is_some() && method == "CompleteWork") {
            Some(owner.admission.lock().await)
        } else {
            None
        };
        let grant = owner.roles.resolve(&binding.team, &binding.agent, now_ms()?).await?;
        if grant.agent_revision != binding.revision {
            return Err(Error::Denied);
        }
        // A policy outage must not prevent completion or release of capacity.
        let check_limits = admitting || method == "ListEligibleWork";
        let limit = if check_limits {
            owner.limit(&binding.team).await?
        } else {
            None
        };
        let capacity = work::Capacity::new(&owner.tasks, limit.as_ref());
        let mut effective = grant.clone();
        if admitting {
            let available = capacity.remaining(&grant, now_ms()?).await?;
            if let Some(limit) = &limit {
                effective.expires_at = effective.expires_at.min(limit.expires_at);
            }
            // Renewal keeps the old reservation. Only a new claim spends
            // additional budget. Completion can release capacity after a cut.
            if matches!(method, "ClaimWork" | "ClaimPrivateWork") {
                effective.claim_capacity = available.ok_or(Error::Denied)?;
            }
            if &self.enrolled_binding(caller).await? != binding
                || owner.roles.resolve(&binding.team, &binding.agent, now_ms()?).await? != grant
            {
                return Err(Error::Denied);
            }
        }
        // Scan reservations before excluding Peer writes. Take locks in
        // admission -> preparation order and reload the Session under both.
        let private = if method == "ClaimPrivateWork" {
            let guard = self.preparation.write().await;
            let current = self.enrolled_member(caller).await?;
            if &current.binding != binding {
                return Err(Error::Denied);
            }
            Some((guard, current))
        } else {
            None
        };
        if admitting && owner.limit(&binding.team).await? != limit {
            return Err(Error::Denied);
        }
        let now = now_ms()?;
        // Bind eligibility to the exact Session Peer. Same Agent, different
        // Session cannot see, claim, renew or complete private-bound work.
        let context = work::Context::agent_for_peer(
            &effective,
            &self.project,
            now,
            member.id().as_str(),
            binding.revision,
            trogon_team::Budget::new(u64::from(limit.is_some())),
        )?;
        let tasks = owner
            .tasks
            .clone()
            .with_headers(audit(PrincipalKind::Agent, &binding.agent)?);
        let reply = if let Some((_guard, current)) = private {
            work::claim_private(self, &tasks, &current, &context, body).await?
        } else if method == "ListEligibleWork" {
            work::list_eligible(capacity, &grant, now, body, self, &member, &context).await?
        } else {
            work::dispatch(&tasks, &context, method, body).await?
        };
        if &self.enrolled_binding(caller).await? != binding
            || owner.roles.resolve(&binding.team, &binding.agent, now_ms()?).await? != grant
            || (check_limits && owner.limit(&binding.team).await? != limit)
        {
            return Err(Error::Denied);
        }
        Ok(reply)
    }
}
