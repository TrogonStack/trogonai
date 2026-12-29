//! Signed administrator API for operator grants within an independent ceiling.
//!
//! Ceiling publish/revoke stays off this surface. The trusted host supplies the
//! authenticated Person as operator, exact Agent revision, and trusted time.

use std::collections::BTreeSet;
use std::num::NonZeroU64;

use trogon_decider_runtime::{Headers, PrincipalKind};
use trogon_team::{
    AgentId as PolicyAgentId, Budget, CapabilityId, GrantOperatorRole, GrantOperatorRoleParams, OperatorId,
    OperatorRoleGrant, ReduceOperatorRole, ReduceOperatorRoleParams, RevokeOperatorRole, RevokeOperatorRoleParams,
    RoleCeiling, RoleId, RolePolicyActor, RolePolicyError, RolePolicyPhase, RolePolicyScope, RolePolicyStreamId,
    UnixMillis,
};
use trogon_team_service::{TeamCaller, TeamOperation, TeamPolicy, TeamServiceError};
use trogonai_proto::teams::{TeamId, TeamScope};

use super::ManagedRoleAccess;
use crate::{RolePolicyApi, RolePolicyDispatchError, RolePolicyJetStreamStore, RolePolicyView};

/// Safe bound shared by ceiling and grant views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationBoundView {
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub claim_capacity: u64,
    pub expires_at: u64,
}

/// Observed policy facts for one Agent revision, including expired grants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationView {
    pub policy_revision: u64,
    pub ceiling: Option<DelegationBoundView>,
    pub grant: Option<DelegationBoundView>,
    pub closed: bool,
    pub can_modify_grant: bool,
    pub observed_at: u64,
}

/// Proposed terms for creating or narrowing an operator grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantOperatorDelegation {
    pub team_id: String,
    pub agent_id: String,
    pub agent_revision: u64,
    pub expected_revision: u64,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub claim_capacity: u64,
    pub expires_at: u64,
}

/// Revoke the stored operator grant, including an expired one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeOperatorDelegation {
    pub team_id: String,
    pub agent_id: String,
    pub agent_revision: u64,
    pub expected_revision: u64,
}

/// Result of a grant, reduce or revoke under CAS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationMutation {
    pub policy_revision: u64,
    pub grant: Option<DelegationBoundView>,
}

/// Trusted host adapter for human operator-delegation management.
pub struct TeamDelegationApi<'a, P> {
    access: &'a ManagedRoleAccess,
    policy: &'a P,
}

impl<'a, P: TeamPolicy> TeamDelegationApi<'a, P> {
    pub fn new(access: &'a ManagedRoleAccess, policy: &'a P) -> Self {
        Self { access, policy }
    }

    pub async fn get(
        &self,
        caller: &TeamCaller,
        team_id: &str,
        agent_id: &str,
        agent_revision: u64,
        observed_at: u64,
    ) -> Result<DelegationView, TeamServiceError> {
        if observed_at == 0 || agent_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        self.authorize(caller, team_id).await?;
        let api = self.role_policy()?;
        let stream = self.stream(team_id, agent_id, agent_revision)?;
        let view = api.get(&stream).await.map_err(map_dispatch)?;
        self.authorize(caller, team_id).await?;
        self.view(caller, &view, observed_at)
    }

    pub async fn grant(
        &self,
        caller: &TeamCaller,
        request: &GrantOperatorDelegation,
        now: u64,
        headers: Headers,
    ) -> Result<DelegationMutation, TeamServiceError> {
        let operator = self.operator(caller)?;
        self.authorize(caller, &request.team_id).await?;
        self.access
            .prepare_operator_grant(
                &request.team_id,
                &request.agent_id,
                request.agent_revision,
                &request.capabilities,
            )
            .await?;
        let api = self.role_policy()?.clone().with_headers(headers);
        let stream = self.stream(&request.team_id, &request.agent_id, request.agent_revision)?;
        let roles = parse_roles(&request.roles)?;
        let capabilities = parse_capabilities(&request.capabilities)?;
        let expected = nonzero(request.expected_revision)?;
        self.authorize(caller, &request.team_id).await?;
        let view = api
            .grant(GrantOperatorRole::new(GrantOperatorRoleParams {
                stream,
                expected_revision: expected,
                operator,
                roles,
                capabilities,
                claim_capacity: Budget::new(request.claim_capacity),
                now: UnixMillis::new(now),
                expires_at: UnixMillis::new(request.expires_at),
            }))
            .await
            .map_err(map_dispatch)?;
        self.authorize(caller, &request.team_id).await?;
        mutation(view)
    }

    pub async fn reduce(
        &self,
        caller: &TeamCaller,
        request: &GrantOperatorDelegation,
        now: u64,
        headers: Headers,
    ) -> Result<DelegationMutation, TeamServiceError> {
        let operator = self.operator(caller)?;
        self.authorize(caller, &request.team_id).await?;
        let api = self.role_policy()?;
        let stream = self.stream(&request.team_id, &request.agent_id, request.agent_revision)?;
        let current = api.get(&stream).await.map_err(map_dispatch)?;
        let Some(prior) = grant_of(&current) else {
            return Err(TeamServiceError::NotFound);
        };
        if prior.operator.as_str() != operator.as_str() {
            return Err(TeamServiceError::Denied);
        }
        if prior.expires_at.get() <= now {
            // Expired grants must be revoked before any new grant; reduce is disabled.
            return Err(TeamServiceError::InvalidInput);
        }
        self.access
            .prepare_operator_grant(
                &request.team_id,
                &request.agent_id,
                request.agent_revision,
                &request.capabilities,
            )
            .await?;
        let roles = parse_roles(&request.roles)?;
        let capabilities = parse_capabilities(&request.capabilities)?;
        let expected = nonzero(request.expected_revision)?;
        self.authorize(caller, &request.team_id).await?;
        let view = api
            .clone()
            .with_headers(headers)
            .reduce(ReduceOperatorRole::new(ReduceOperatorRoleParams {
                stream,
                expected_revision: expected,
                operator,
                roles,
                capabilities,
                claim_capacity: Budget::new(request.claim_capacity),
                now: UnixMillis::new(now),
                expires_at: UnixMillis::new(request.expires_at),
            }))
            .await
            .map_err(map_dispatch)?;
        self.authorize(caller, &request.team_id).await?;
        mutation(view)
    }

    pub async fn revoke(
        &self,
        caller: &TeamCaller,
        request: &RevokeOperatorDelegation,
        now: u64,
        headers: Headers,
    ) -> Result<DelegationMutation, TeamServiceError> {
        let operator = self.operator(caller)?;
        self.authorize(caller, &request.team_id).await?;
        let api = self.role_policy()?;
        let stream = self.stream(&request.team_id, &request.agent_id, request.agent_revision)?;
        let current = api.get(&stream).await.map_err(map_dispatch)?;
        let Some(prior) = grant_of(&current) else {
            return Err(TeamServiceError::NotFound);
        };
        // Only the original operator may revoke, including an expired grant.
        if prior.operator.as_str() != operator.as_str() {
            return Err(TeamServiceError::Denied);
        }
        let expected = nonzero(request.expected_revision)?;
        self.authorize(caller, &request.team_id).await?;
        let view = api
            .clone()
            .with_headers(headers)
            .revoke_grant(RevokeOperatorRole::new(RevokeOperatorRoleParams {
                stream,
                expected_revision: expected,
                actor: RolePolicyActor::Operator(operator),
                now: UnixMillis::new(now),
            }))
            .await
            .map_err(map_dispatch)?;
        self.authorize(caller, &request.team_id).await?;
        mutation(view)
    }

    fn role_policy(&self) -> Result<&RolePolicyApi<RolePolicyJetStreamStore>, TeamServiceError> {
        self.access.role_policy.as_ref().ok_or(TeamServiceError::NotFound)
    }

    fn stream(
        &self,
        team_id: &str,
        agent_id: &str,
        agent_revision: u64,
    ) -> Result<RolePolicyStreamId, TeamServiceError> {
        let agent = PolicyAgentId::new(agent_id.to_owned()).map_err(|_| TeamServiceError::InvalidInput)?;
        let scope = RolePolicyScope::new(
            self.access.tenant.value.clone(),
            self.access.project.value.clone(),
            team_id.to_owned(),
            agent,
            agent_revision,
        )
        .map_err(|_| TeamServiceError::InvalidInput)?;
        RolePolicyStreamId::try_from(scope).map_err(|_| TeamServiceError::InvalidInput)
    }

    fn operator(&self, caller: &TeamCaller) -> Result<OperatorId, TeamServiceError> {
        let principal = caller.principal();
        if principal.kind() != PrincipalKind::Person {
            return Err(TeamServiceError::Denied);
        }
        OperatorId::new(principal.id().as_str()).map_err(|_| TeamServiceError::Denied)
    }

    async fn authorize(&self, caller: &TeamCaller, team_id: &str) -> Result<(), TeamServiceError> {
        if caller.tenant() != &self.access.tenant || team_id.is_empty() {
            return Err(TeamServiceError::Denied);
        }
        let scope = TeamScope {
            tenant_id: self.access.tenant.clone().into(),
            project_id: self.access.project.clone().into(),
            team_id: TeamId {
                value: Some(team_id.to_owned()),
            }
            .into(),
        };
        self.policy
            .authorize(caller.principal(), &scope, TeamOperation::ManageRoles)
            .await
    }

    fn view(
        &self,
        caller: &TeamCaller,
        view: &RolePolicyView,
        observed_at: u64,
    ) -> Result<DelegationView, TeamServiceError> {
        let operator = self.operator(caller)?;
        let policy_revision = view.revision().unwrap_or(0);
        let (ceiling, grant, closed, can_modify_grant) = match view.phase() {
            RolePolicyPhase::Missing => (None, None, false, false),
            RolePolicyPhase::CeilingRevoked { .. } => (None, None, true, false),
            RolePolicyPhase::Bound { ceiling, grant } => {
                let bound = Some(ceiling_bound(ceiling));
                let stored = grant.as_ref().map(grant_bound);
                let can_modify = match grant {
                    None => ceiling.issuer.as_str() != operator.as_str() && ceiling.expires_at.get() > observed_at,
                    Some(prior) if prior.operator.as_str() == operator.as_str() => true,
                    Some(_) => false,
                };
                (bound, stored, false, can_modify)
            }
        };
        Ok(DelegationView {
            policy_revision,
            ceiling,
            grant,
            closed,
            can_modify_grant,
            observed_at,
        })
    }
}

fn mutation(view: RolePolicyView) -> Result<DelegationMutation, TeamServiceError> {
    let policy_revision = view.revision().ok_or(TeamServiceError::Unavailable)?;
    if policy_revision == 0 {
        return Err(TeamServiceError::Unavailable);
    }
    Ok(DelegationMutation {
        policy_revision,
        grant: grant_of(&view).map(grant_bound),
    })
}

fn grant_of(view: &RolePolicyView) -> Option<&OperatorRoleGrant> {
    match view.phase() {
        RolePolicyPhase::Bound { grant: Some(grant), .. } => Some(grant),
        _ => None,
    }
}

fn ceiling_bound(ceiling: &RoleCeiling) -> DelegationBoundView {
    DelegationBoundView {
        roles: ceiling.roles.iter().map(|role| role.as_str().to_owned()).collect(),
        capabilities: ceiling
            .capabilities
            .iter()
            .map(|capability| capability.as_str().to_owned())
            .collect(),
        claim_capacity: ceiling.claim_capacity.get(),
        expires_at: ceiling.expires_at.get(),
    }
}

fn grant_bound(grant: &OperatorRoleGrant) -> DelegationBoundView {
    DelegationBoundView {
        roles: grant.roles.iter().map(|role| role.as_str().to_owned()).collect(),
        capabilities: grant
            .capabilities
            .iter()
            .map(|capability| capability.as_str().to_owned())
            .collect(),
        claim_capacity: grant.claim_capacity.get(),
        expires_at: grant.expires_at.get(),
    }
}

fn parse_roles(values: &[String]) -> Result<BTreeSet<RoleId>, TeamServiceError> {
    let mut parsed = BTreeSet::new();
    for value in values {
        if value.is_empty()
            || value.trim() != value
            || !parsed.insert(RoleId::new(value.clone()).map_err(|_| TeamServiceError::InvalidInput)?)
        {
            return Err(TeamServiceError::InvalidInput);
        }
    }
    Ok(parsed)
}

fn parse_capabilities(values: &[String]) -> Result<BTreeSet<CapabilityId>, TeamServiceError> {
    let mut parsed = BTreeSet::new();
    for value in values {
        if value.is_empty()
            || value.trim() != value
            || !parsed.insert(CapabilityId::new(value.clone()).map_err(|_| TeamServiceError::InvalidInput)?)
        {
            return Err(TeamServiceError::InvalidInput);
        }
    }
    Ok(parsed)
}

fn nonzero(value: u64) -> Result<NonZeroU64, TeamServiceError> {
    NonZeroU64::new(value).ok_or(TeamServiceError::InvalidInput)
}

fn map_dispatch(error: RolePolicyDispatchError) -> TeamServiceError {
    match error {
        RolePolicyDispatchError::Unavailable => TeamServiceError::Unavailable,
        RolePolicyDispatchError::Conflict => TeamServiceError::Conflict,
        RolePolicyDispatchError::HistoryLimit => TeamServiceError::HistoryLimit,
        RolePolicyDispatchError::InvalidHistory => TeamServiceError::Denied,
        RolePolicyDispatchError::Decide(reason) => map_decide(reason),
    }
}

fn map_decide(error: RolePolicyError) -> TeamServiceError {
    match error {
        RolePolicyError::StaleRevision | RolePolicyError::GrantPresent | RolePolicyError::AlreadyBound => {
            TeamServiceError::Conflict
        }
        RolePolicyError::MissingCeiling | RolePolicyError::MissingGrant | RolePolicyError::CeilingRevoked => {
            TeamServiceError::NotFound
        }
        RolePolicyError::InvalidExpiry
        | RolePolicyError::InvalidId
        | RolePolicyError::InvalidScope
        | RolePolicyError::InvalidAgentRevision
        | RolePolicyError::InvalidRevision => TeamServiceError::InvalidInput,
        RolePolicyError::HistoryLimit => TeamServiceError::HistoryLimit,
        RolePolicyError::AboveCeiling
        | RolePolicyError::Elevation
        | RolePolicyError::IdentityConflict
        | RolePolicyError::WrongIssuer
        | RolePolicyError::WrongStream
        | RolePolicyError::EventMismatch
        | RolePolicyError::InvalidSnapshot => TeamServiceError::Denied,
    }
}
