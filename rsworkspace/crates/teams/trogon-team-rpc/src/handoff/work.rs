//! Translate authenticated TeamWorkService bytes onto [`WorkApi`].
//!
//! The host supplies the verified tenant, project, team, trusted clock and
//! (for Agents) live role eligibility, capabilities, capacity and lease bound.
//! This module never trusts caller, authority, time, capacity or capabilities
//! from the request payload.

mod discovery;
mod encode;
mod error;
mod private_offer;
mod request;
pub(super) use private_offer::offer_private;

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::num::NonZeroU64;

use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_team::{
    Budget, CallerId, CancelWork, CapabilityId, ClaimWork, ClaimWorkParams, CompleteWork, CompleteWorkParams,
    CorrelationId, EvidenceRef, FencingToken, OfferId, OfferWork, PrivateRecipient, RenewWork, ResultId, RoleId,
    TaskId, UnixMillis, WorkPhase, WorkScope, WorkStreamId,
};
use trogon_team_nats::{WorkApi, WorkView};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::ProjectId;

pub(super) use discovery::{Capacity, claim_private, has_offer, list_eligible, reserved_budget};
use encode::encode_response;
pub(super) use error::rejected;
use request::{Action, Request};

use super::constants::MAX_LEASE_MS;
use trogon_team_nats::RoleAssignment;

/// Host-verified scope shared by every TeamWorkService call.
#[derive(Debug, Clone, PartialEq)]
pub struct Scope {
    pub tenant_id: String,
    pub project_id: ProjectId,
    pub team_id: String,
}

/// Live Agent eligibility the host already verified against membership.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentEligibility {
    pub caller: CallerId,
    pub live_roles: BTreeSet<RoleId>,
    pub capabilities: BTreeSet<CapabilityId>,
    pub capacity: Budget,
    minimum_budget: Budget,
    /// Live grant deadline from the trusted host (Unix milliseconds).
    pub grant_expires_at: UnixMillis,
    private_recipient: PrivateRecipient,
}

/// Authenticated caller context. Authority never comes from the protobuf body.
#[derive(Debug, Clone, PartialEq)]
pub enum Context {
    /// Verified human administrator for the project team.
    HumanAdmin { scope: Scope, now: UnixMillis },
    /// Verified Agent with current role, capability and capacity facts.
    Agent {
        scope: Scope,
        now: UnixMillis,
        eligibility: AgentEligibility,
    },
}

impl Context {
    /// Verified human administrator for one project team.
    pub fn admin(tenant: &str, project: &ProjectId, team: &str, now_ms: u64) -> Self {
        Self::HumanAdmin {
            scope: Scope {
                tenant_id: tenant.to_owned(),
                project_id: project.clone(),
                team_id: team.to_owned(),
            },
            now: UnixMillis::new(now_ms),
        }
    }

    /// Verified Agent bound to the exact Session Peer and revision pin.
    pub(super) fn agent_for_peer(
        grant: &RoleAssignment,
        project: &ProjectId,
        now_ms: u64,
        peer_id: &str,
        agent_revision: u64,
        minimum_budget: Budget,
    ) -> Result<Self, Error> {
        if grant.agent_revision != agent_revision {
            return Err(Error::Denied);
        }
        let caller = CallerId::new(&grant.agent_id).map_err(|_| Error::Denied)?;
        let recipient = PrivateRecipient::new(caller, peer_id.to_owned(), agent_revision).map_err(|_| Error::Denied)?;
        if grant.project_id != project.value || grant.expires_at <= now_ms {
            return Err(Error::Denied);
        }
        Ok(Self::Agent {
            scope: Scope {
                tenant_id: grant.tenant_id.clone(),
                project_id: project.clone(),
                team_id: grant.team_id.clone(),
            },
            now: UnixMillis::new(now_ms),
            eligibility: AgentEligibility {
                caller: CallerId::new(&grant.agent_id).map_err(|_| Error::Denied)?,
                live_roles: grant
                    .roles
                    .iter()
                    .map(RoleId::new)
                    .collect::<Result<_, _>>()
                    .map_err(|_| Error::Denied)?,
                capabilities: grant
                    .capabilities
                    .iter()
                    .map(CapabilityId::new)
                    .collect::<Result<_, _>>()
                    .map_err(|_| Error::Denied)?,
                capacity: Budget::new(grant.claim_capacity),
                minimum_budget,
                grant_expires_at: UnixMillis::new(grant.expires_at),
                private_recipient: recipient,
            },
        })
    }

    fn scope(&self) -> &Scope {
        match self {
            Self::HumanAdmin { scope, .. } | Self::Agent { scope, .. } => scope,
        }
    }

    fn now(&self) -> UnixMillis {
        match self {
            Self::HumanAdmin { now, .. } | Self::Agent { now, .. } => *now,
        }
    }

    fn agent_eligibility(&self) -> Option<&AgentEligibility> {
        match self {
            Self::HumanAdmin { .. } => None,
            Self::Agent { eligibility, .. } => Some(eligibility),
        }
    }
}

/// Dispatch one TeamWorkService method through the work store.
///
/// Humans may offer, get and cancel. Agents may get, claim, renew and complete.
/// Claim, renew and complete take caller, clock, roles, capabilities, capacity
/// and lease bounds only from [`Context`].
pub async fn dispatch<S>(api: &WorkApi<S>, context: &Context, method: &str, body: &[u8]) -> Result<Vec<u8>, Error>
where
    S: StreamRead<WorkStreamId> + StreamAppend<WorkStreamId>,
{
    let request = Request::decode(method, body, context.scope())?;
    dispatch_request(api, context, method, request).await
}

async fn dispatch_request<S>(
    api: &WorkApi<S>,
    context: &Context,
    method: &str,
    request: Request,
) -> Result<Vec<u8>, Error>
where
    S: StreamRead<WorkStreamId> + StreamAppend<WorkStreamId>,
{
    match (&request.action, context.agent_eligibility()) {
        (Action::Offer(_) | Action::Cancel(_), Some(_)) => return Err(Error::Denied),
        (Action::Claim(_) | Action::Renew(_) | Action::Complete(_), None) => return Err(Error::Denied),
        _ => {}
    }

    let view = match request.action {
        Action::Offer(offer) => {
            let command = OfferWork::new(
                request.stream.clone(),
                OfferId::new(offer.offer_id).map_err(|_| Error::InvalidInput)?,
                RoleId::new(offer.role_id).map_err(|_| Error::InvalidInput)?,
                CorrelationId::new(offer.correlation_id).map_err(|_| Error::InvalidInput)?,
                EvidenceRef::new(offer.evidence_ref).map_err(|_| Error::InvalidInput)?,
                offer
                    .required_capabilities
                    .into_iter()
                    .map(CapabilityId::new)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| Error::InvalidInput)?,
                Budget::new(offer.budget),
            );
            let command = match offer.recipient {
                Some(recipient) => command.with_private_recipient(recipient),
                None => command,
            };
            api.offer(command).await.map_err(rejected)?
        }
        Action::Get => {
            let view = api.get(&request.stream).await.map_err(rejected)?;
            if let Some(eligibility) = context.agent_eligibility() {
                authorize_read(&view, eligibility, context.now())?;
            }
            view
        }
        Action::Cancel(cancel) => {
            cancel_work(
                api,
                &request.stream,
                cancel.expected,
                cancel.fencing_token,
                context.now(),
            )
            .await?
        }
        Action::Claim(claim) => {
            let eligibility = context.agent_eligibility().ok_or(Error::Denied)?;
            require_live_grant(eligibility, context.now())?;
            let role = RoleId::new(claim.role_id).map_err(|_| Error::InvalidInput)?;
            if !eligibility.live_roles.contains(&role) {
                return Err(Error::Denied);
            }
            let budget = Budget::new(claim.budget);
            if budget < eligibility.minimum_budget || budget > eligibility.capacity {
                return Err(Error::Denied);
            }
            let expires_at = lease_expires(context.now(), eligibility.grant_expires_at, None)?;
            // Ordinary ClaimWork never supplies a recipient. Only ClaimPrivateWork
            // may attach the host-verified Session Peer after inbox checks.
            let mut command = ClaimWork::new(ClaimWorkParams {
                stream: request.stream.clone(),
                expected_revision: claim.expected,
                caller: eligibility.caller.clone(),
                role,
                live_roles: eligibility.live_roles.clone(),
                capabilities: eligibility.capabilities.clone(),
                capacity: eligibility.capacity,
                budget,
                now: context.now(),
                expires_at,
            });
            if method == "ClaimPrivateWork" {
                let recipient = eligibility.private_recipient.clone();
                command = command.with_private_recipient(recipient);
            }
            api.claim(command).await.map_err(rejected)?
        }
        Action::Renew(renew) => {
            let eligibility = context.agent_eligibility().ok_or(Error::Denied)?;
            let claim = authorize_holder(api, &request.stream, eligibility, context.now()).await?;
            let expires_at = lease_expires(context.now(), eligibility.grant_expires_at, Some(claim.expires_at))?;
            api.renew(RenewWork::new(
                request.stream.clone(),
                renew.expected,
                FencingToken::new(renew.fencing_token).map_err(|_| Error::InvalidInput)?,
                eligibility.caller.clone(),
                context.now(),
                expires_at,
            ))
            .await
            .map_err(rejected)?
        }
        Action::Complete(complete) => {
            let eligibility = context.agent_eligibility().ok_or(Error::Denied)?;
            let live = api.get(&request.stream).await.map_err(rejected)?;
            // The Decider must see exact repeats even after completion.
            if matches!(live.phase(), WorkPhase::Completed { .. }) {
                authorize_read(&live, eligibility, context.now())?;
            } else {
                require_holder(&live, eligibility, context.now())?;
            }
            let completed = api
                .complete(CompleteWork::new(CompleteWorkParams {
                    stream: request.stream.clone(),
                    expected_revision: complete.expected,
                    fencing_token: FencingToken::new(complete.fencing_token).map_err(|_| Error::InvalidInput)?,
                    caller: eligibility.caller.clone(),
                    result_id: ResultId::new(complete.result_id).map_err(|_| Error::InvalidInput)?,
                    correlation: CorrelationId::new(complete.correlation_id).map_err(|_| Error::InvalidInput)?,
                    evidence: EvidenceRef::new(complete.evidence_ref).map_err(|_| Error::InvalidInput)?,
                    now: context.now(),
                }))
                .await
                .map_err(rejected)?;
            if !matches!(live.phase(), WorkPhase::Completed { .. })
                && matches!(completed.phase(), WorkPhase::Completed { .. })
            {
                tracing::info!(target: "trogon_team_rpc::handoff", { "trogonai.peer.stage" = %"work_completed" }, "work completion confirmed");
            }
            completed
        }
    };

    encode_response(method, &view, context)
}

struct LiveClaim {
    expires_at: UnixMillis,
}

async fn cancel_work<S>(
    api: &WorkApi<S>,
    stream: &WorkStreamId,
    expected: NonZeroU64,
    fencing_token: Option<u64>,
    now: UnixMillis,
) -> Result<WorkView, Error>
where
    S: StreamRead<WorkStreamId> + StreamAppend<WorkStreamId>,
{
    match fencing_token {
        None => api
            .cancel(CancelWork::offered(stream.clone(), expected, now))
            .await
            .map_err(rejected),
        Some(token) => {
            let live = api.get(stream).await.map_err(rejected)?;
            let WorkPhase::Claimed {
                fencing_token: held,
                caller,
                ..
            } = live.phase()
            else {
                return Err(Error::Conflict);
            };
            let fence = FencingToken::new(token).map_err(|_| Error::InvalidInput)?;
            if *held != fence {
                return Err(Error::Conflict);
            }
            api.cancel(CancelWork::claimed(
                stream.clone(),
                expected,
                fence,
                caller.clone(),
                now,
            ))
            .await
            .map_err(rejected)
        }
    }
}

async fn authorize_holder<S>(
    api: &WorkApi<S>,
    stream: &WorkStreamId,
    eligibility: &AgentEligibility,
    now: UnixMillis,
) -> Result<LiveClaim, Error>
where
    S: StreamRead<WorkStreamId> + StreamAppend<WorkStreamId>,
{
    require_live_grant(eligibility, now)?;
    let live = api.get(stream).await.map_err(rejected)?;
    require_holder(&live, eligibility, now)
}

fn authorize_read(view: &WorkView, eligibility: &AgentEligibility, now: UnixMillis) -> Result<(), Error> {
    require_live_grant(eligibility, now)?;
    require_private_access(view.snapshot.private_recipient.as_ref(), eligibility)?;
    let (role, capabilities) = match view.phase() {
        WorkPhase::Missing => return Err(Error::NotFound),
        WorkPhase::Offered {
            role,
            required_capabilities,
            ..
        }
        | WorkPhase::Claimed {
            role,
            required_capabilities,
            ..
        }
        | WorkPhase::Completed {
            role,
            required_capabilities,
            ..
        } => (role, required_capabilities.as_slice()),
        WorkPhase::Cancelled { role, .. } => (role, &[][..]),
    };
    if !eligibility.live_roles.contains(role) || !capabilities.iter().all(|cap| eligibility.capabilities.contains(cap))
    {
        return Err(Error::Denied);
    }
    Ok(())
}

fn require_private_access(bound: Option<&PrivateRecipient>, eligibility: &AgentEligibility) -> Result<(), Error> {
    match bound {
        None => Ok(()),
        Some(bound) if &eligibility.private_recipient == bound => Ok(()),
        Some(_) => Err(Error::Denied),
    }
}

fn require_holder(view: &WorkView, eligibility: &AgentEligibility, now: UnixMillis) -> Result<LiveClaim, Error> {
    authorize_read(view, eligibility, now)?;
    match view.phase() {
        WorkPhase::Claimed {
            caller,
            budget,
            expires_at,
            ..
        } => {
            if caller != &eligibility.caller || *budget > eligibility.capacity {
                return Err(Error::Denied);
            }
            if *expires_at <= now {
                return Err(Error::Conflict);
            }
            Ok(LiveClaim {
                expires_at: *expires_at,
            })
        }
        WorkPhase::Missing => Err(Error::NotFound),
        WorkPhase::Offered { .. } | WorkPhase::Completed { .. } | WorkPhase::Cancelled { .. } => Err(Error::Conflict),
    }
}

fn require_live_grant(eligibility: &AgentEligibility, now: UnixMillis) -> Result<(), Error> {
    if eligibility.grant_expires_at <= now {
        return Err(Error::Denied);
    }
    Ok(())
}

fn lease_expires(
    now: UnixMillis,
    grant_expires: UnixMillis,
    current_claim_expires: Option<UnixMillis>,
) -> Result<UnixMillis, Error> {
    let lease = MAX_LEASE_MS;
    let mut expires = now.get().checked_add(lease).ok_or(Error::InvalidInput)?;
    expires = expires.min(grant_expires.get());
    if expires <= now.get() {
        return Err(Error::Denied);
    }
    if let Some(current) = current_claim_expires
        && expires <= current.get()
    {
        return Err(Error::Conflict);
    }
    Ok(UnixMillis::new(expires))
}

pub(super) fn stream(tenant: &str, project: &str, team: &str, task_id: &str) -> Result<WorkStreamId, Error> {
    let scope = WorkScope::new(
        tenant,
        project,
        team,
        TaskId::new(task_id).map_err(|_| Error::InvalidInput)?,
    )
    .map_err(|_| Error::InvalidInput)?;
    WorkStreamId::try_from(scope).map_err(|_| Error::InvalidInput)
}

pub(super) fn revision(value: Option<u64>) -> Result<NonZeroU64, Error> {
    value.and_then(NonZeroU64::new).ok_or(Error::InvalidInput)
}
