//! Opt-in bounded Agent claim helper over eligible role offers.
//!
//! Each discovery scan makes at most eight claim attempts under the caller's
//! budget bound. Ordinary role workers use ClaimWork. Dedicated private role
//! workers use ClaimPrivateWork exclusively with the live attachment and never
//! fall back to ClaimWork. The helper never executes work, renews leases,
//! stores state, or prompts a model.

use std::num::NonZeroU64;
use std::time::Duration;

use async_trait::async_trait;
use grpc_nats_micro::ReplyError;
use trogon_peer_nats::{PeerRequestError, PeerRpcClientError};
use trogonai_proto::google::rpc::Code;
use trogonai_proto::peers::v1alpha1::AttachmentRef;
use trogonai_proto::teams::{
    ClaimPrivateWorkRequest, ClaimPrivateWorkResponse, ClaimWorkRequest, ClaimWorkResponse, EligibleWork,
    GetWorkRequest, ListEligibleWorkRequest, ListEligibleWorkResponse, ProjectId, TeamId, WorkView, WorkerMatch,
};

use crate::ClaimedAssignment;
use crate::WorkRpcClient;
use crate::constants::{MAX_CLAIM_ATTEMPTS, WORK_PAGE_LIMIT, WORK_PAGE_SIZE};

#[cfg(test)]
mod tests;

/// Fail-closed error from discovery or a claim attempt.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClaimNextError {
    #[error("work pool discovery denied")]
    DiscoveryDenied,
    #[error("work pool discovery failed")]
    DiscoveryFailed,
    #[error("work pool discovery returned corrupt data")]
    DiscoveryCorrupt,
    #[error("work offer for task `{task_id}` is corrupt")]
    OfferCorrupt { task_id: String },
    #[error("claim for task `{task_id}` was denied")]
    ClaimDenied { task_id: String },
    #[error("claim for task `{task_id}` timed out with an ambiguous outcome")]
    ClaimTimedOut { task_id: String },
    #[error("claim for task `{task_id}` has an ambiguous outcome")]
    ClaimAmbiguous { task_id: String },
    #[error("claim for task `{task_id}` returned corrupt data")]
    ClaimCorrupt { task_id: String },
}

/// Classified RPC fault used by the pool helper and deterministic tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolFault {
    Conflict,
    Denied,
    TimedOut,
    Ambiguous,
    Corrupt,
    Failed,
}

#[derive(Debug, Clone, Copy)]
enum OfferKind<'a> {
    Any,
    PrivateReady { attachment: &'a AttachmentRef },
}

/// Internal adapter for discovery and claim so race and timeout paths stay
/// deterministic in unit tests without a live broker.
#[async_trait]
trait WorkPoolRpc: Send + Sync {
    async fn list_page(&self, request: &ListEligibleWorkRequest) -> Result<ListEligibleWorkResponse, PoolFault>;

    async fn claim_work(&self, request: ClaimWorkRequest) -> Result<ClaimWorkResponse, PoolFault>;

    async fn claim_private_work(&self, request: ClaimPrivateWorkRequest)
    -> Result<ClaimPrivateWorkResponse, PoolFault>;
}

#[async_trait]
impl WorkPoolRpc for WorkRpcClient {
    async fn list_page(&self, request: &ListEligibleWorkRequest) -> Result<ListEligibleWorkResponse, PoolFault> {
        self.list_eligible_work(request).await.map_err(classify_rpc)
    }

    async fn claim_work(&self, request: ClaimWorkRequest) -> Result<ClaimWorkResponse, PoolFault> {
        self.claim_work(&request).await.map_err(classify_rpc)
    }

    async fn claim_private_work(
        &self,
        request: ClaimPrivateWorkRequest,
    ) -> Result<ClaimPrivateWorkResponse, PoolFault> {
        self.claim_private_work(&request).await.map_err(classify_rpc)
    }
}

/// Claim the next eligible offer for `role_id` whose full offer budget fits
/// `maximum_budget`. Discovers once; retries another candidate only after a
/// definite claim conflict; fails closed on authorization, corruption, timeout,
/// or an ambiguous claim outcome.
pub async fn claim_next_for_role(
    client: &WorkRpcClient,
    project_id: ProjectId,
    team_id: TeamId,
    role_id: &str,
    maximum_budget: u64,
) -> Result<Option<WorkView>, ClaimNextError> {
    claim_next_for_role_with(
        client,
        project_id,
        team_id,
        role_id,
        maximum_budget,
        OfferKind::Any,
        async || Ok(()),
    )
    .await
}

/// Poll after empty scans for up to `wait`. A zero duration scans once.
/// Never cancel a started scan at the deadline: a claim may already have
/// committed. Any error, including an uncertain result, ends the wait.
pub async fn wait_for_role(
    client: &WorkRpcClient,
    project_id: ProjectId,
    team_id: TeamId,
    role_id: &str,
    maximum_budget: u64,
    wait: Duration,
) -> Result<Option<WorkView>, ClaimNextError> {
    poll_until_claim(wait, async || {
        claim_next_for_role(client, project_id.clone(), team_id.clone(), role_id, maximum_budget).await
    })
    .await
}

/// A dedicated Session waits for one offer whose correlation matches its private inbox.
pub struct PrivateRole {
    pub project: ProjectId,
    pub team: TeamId,
    pub role: String,
    pub maximum_budget: NonZeroU64,
    pub wait: Duration,
}

/// Renew the attachment before each page. Never drop a pending claim RPC to
/// handle a heartbeat or a wait timeout. A lost lease stops discovery.
pub async fn wait_for_private_role(
    work: &WorkRpcClient,
    rpc: &trogon_peer_nats::PeerRpcClient,
    attachment: &AttachmentRef,
    request: PrivateRole,
) -> Result<Option<ClaimedAssignment>, ClaimNextError> {
    let view = poll_until_claim(request.wait, async || {
        claim_next_for_role_with(
            work,
            request.project.clone(),
            request.team.clone(),
            &request.role,
            request.maximum_budget.get(),
            OfferKind::PrivateReady { attachment },
            async || {
                crate::connector::report_presence(
                    rpc,
                    attachment,
                    trogonai_proto::peers::v1alpha1::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER,
                    false,
                    Some((request.role.as_str(), request.maximum_budget)),
                )
                .await
                .map_err(|_| ClaimNextError::DiscoveryFailed)
            },
        )
        .await
    })
    .await?;
    view.map(|claim| assignment_from_claim(request.project, request.team, &claim))
        .transpose()
}

/// Build a dedicated claim handle from a validated claim view. Never invents a
/// fencing token or revision when the host omitted them.
fn assignment_from_claim(
    project_id: ProjectId,
    team_id: TeamId,
    work: &WorkView,
) -> Result<ClaimedAssignment, ClaimNextError> {
    let task_id = work
        .task_id
        .clone()
        .filter(|id| opaque(id))
        .ok_or(ClaimNextError::DiscoveryCorrupt)?;
    let corrupt = || ClaimNextError::ClaimCorrupt {
        task_id: task_id.clone(),
    };
    let revision = work.revision.and_then(NonZeroU64::new).ok_or_else(corrupt)?;
    let fencing_token = work.fencing_token.and_then(NonZeroU64::new).ok_or_else(corrupt)?;
    if work.status.as_deref() != Some("claimed")
        || !work
            .correlation_id
            .as_deref()
            .is_some_and(|id| trogon_peer::MessageId::new(id).is_ok())
    {
        return Err(corrupt());
    }
    Ok(ClaimedAssignment {
        task: GetWorkRequest {
            project_id: project_id.into(),
            team_id: team_id.into(),
            task_id: Some(task_id),
        },
        revision,
        fencing_token,
    })
}

async fn poll_until_claim(
    wait: Duration,
    mut scan: impl AsyncFnMut() -> Result<Option<WorkView>, ClaimNextError>,
) -> Result<Option<WorkView>, ClaimNextError> {
    let started = tokio::time::Instant::now();
    loop {
        if let Some(work) = scan().await? {
            return Ok(Some(work));
        }
        let remaining = wait.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(None);
        }
        tokio::time::sleep(crate::constants::POLL.min(remaining)).await;
        if started.elapsed() >= wait {
            return Ok(None);
        }
    }
}

async fn claim_next_for_role_with<C: WorkPoolRpc>(
    client: &C,
    project_id: ProjectId,
    team_id: TeamId,
    role_id: &str,
    maximum_budget: u64,
    kind: OfferKind<'_>,
    mut before_page: impl AsyncFnMut() -> Result<(), ClaimNextError>,
) -> Result<Option<WorkView>, ClaimNextError> {
    let mut request = ListEligibleWorkRequest {
        project_id: project_id.clone().into(),
        team_id: team_id.clone().into(),
        page_size: Some(WORK_PAGE_SIZE),
        after_task_id: None,
        // Older hosts may return unfiltered pages. Recheck every candidate below.
        worker_match: WorkerMatch {
            role_id: Some(role_id.to_owned()),
            maximum_budget: Some(maximum_budget),
            private_ready: Some(matches!(kind, OfferKind::PrivateReady { .. })),
        }
        .into(),
    };
    let mut attempts = 0usize;
    for _ in 0..WORK_PAGE_LIMIT {
        before_page().await?;
        let page = client.list_page(&request).await.map_err(discovery_error)?;
        validate_page(&page, request.after_task_id.as_deref())?;
        for offer in page.offers {
            let Some(candidate) = match_offer(&offer, role_id, maximum_budget, kind)? else {
                continue;
            };

            attempts += 1;

            let claim = ClaimWorkRequest {
                project_id: project_id.clone().into(),
                team_id: team_id.clone().into(),
                task_id: Some(candidate.task_id.clone()),
                expected_revision: Some(candidate.revision),
                role_id: Some(candidate.role_id.clone()),
                budget: Some(candidate.offer_budget),
            };

            match claim_candidate(client, kind, claim).await {
                Ok(response) => {
                    let work = require_claimed_work(response, &candidate)?;
                    return Ok(Some(work));
                }
                Err(PoolFault::Conflict) if attempts == MAX_CLAIM_ATTEMPTS => return Ok(None),
                Err(PoolFault::Conflict) => continue,
                Err(PoolFault::Denied) => {
                    return Err(ClaimNextError::ClaimDenied {
                        task_id: candidate.task_id,
                    });
                }
                Err(PoolFault::TimedOut) => {
                    return Err(ClaimNextError::ClaimTimedOut {
                        task_id: candidate.task_id,
                    });
                }
                Err(PoolFault::Ambiguous | PoolFault::Failed) => {
                    return Err(ClaimNextError::ClaimAmbiguous {
                        task_id: candidate.task_id,
                    });
                }
                Err(PoolFault::Corrupt) => {
                    return Err(ClaimNextError::ClaimCorrupt {
                        task_id: candidate.task_id,
                    });
                }
            }
        }
        if page.next_after_task_id.is_none() {
            return Ok(None);
        }
        request.after_task_id = page.next_after_task_id;
    }
    // An unbounded or shifting list must never look like an empty queue.
    Err(ClaimNextError::DiscoveryFailed)
}

async fn claim_candidate<C: WorkPoolRpc>(
    client: &C,
    kind: OfferKind<'_>,
    claim: ClaimWorkRequest,
) -> Result<ClaimWorkResponse, PoolFault> {
    match kind {
        OfferKind::Any => client.claim_work(claim).await,
        OfferKind::PrivateReady { attachment } => {
            if !attachment.peer_id.as_deref().is_some_and(opaque)
                || !attachment.connector_id.as_deref().is_some_and(opaque)
                || attachment.generation.unwrap_or_default() == 0
            {
                return Err(PoolFault::Corrupt);
            }
            let request = ClaimPrivateWorkRequest {
                claim: claim.into(),
                peer_id: attachment.peer_id.clone(),
                connector_id: attachment.connector_id.clone(),
                generation: attachment.generation,
            };
            client
                .claim_private_work(request)
                .await
                .map(|response| ClaimWorkResponse { work: response.work })
        }
    }
}

fn discovery_error(error: PoolFault) -> ClaimNextError {
    match error {
        PoolFault::Denied => ClaimNextError::DiscoveryDenied,
        PoolFault::Corrupt => ClaimNextError::DiscoveryCorrupt,
        PoolFault::Conflict | PoolFault::TimedOut | PoolFault::Ambiguous | PoolFault::Failed => {
            ClaimNextError::DiscoveryFailed
        }
    }
}

fn validate_page(page: &ListEligibleWorkResponse, after: Option<&str>) -> Result<(), ClaimNextError> {
    let mut previous = after;
    for offer in &page.offers {
        let id = offer
            .task_id
            .as_deref()
            .filter(|id| opaque(id))
            .ok_or(ClaimNextError::DiscoveryCorrupt)?;
        if previous.is_some_and(|last| id <= last) {
            return Err(ClaimNextError::DiscoveryCorrupt);
        }
        previous = Some(id);
    }
    if page.offers.len() > WORK_PAGE_SIZE as usize
        || page
            .next_after_task_id
            .as_deref()
            .is_some_and(|next| page.offers.is_empty() || Some(next) != previous)
    {
        return Err(ClaimNextError::DiscoveryCorrupt);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    task_id: String,
    revision: u64,
    role_id: String,
    offer_budget: u64,
}

fn opaque(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && value.len() <= 128 && !value.chars().any(char::is_control)
}

fn match_offer(
    offer: &EligibleWork,
    role_id: &str,
    maximum_budget: u64,
    kind: OfferKind<'_>,
) -> Result<Option<Candidate>, ClaimNextError> {
    if matches!(kind, OfferKind::Any) && offer.private_only == Some(true) {
        return Ok(None);
    }
    if matches!(kind, OfferKind::PrivateReady { .. }) && offer.private_request_ready != Some(true) {
        return Ok(None);
    }

    let offer_role = offer
        .role_id
        .as_deref()
        .filter(|role| opaque(role))
        .ok_or(ClaimNextError::DiscoveryCorrupt)?;
    if offer_role != role_id {
        return Ok(None);
    }

    let task_id = offer
        .task_id
        .clone()
        .filter(|value| opaque(value))
        .ok_or(ClaimNextError::DiscoveryCorrupt)?;
    let revision = offer.revision.filter(|value| *value > 0);
    let offer_budget = offer.offer_budget.filter(|budget| *budget > 0);
    let (Some(revision), Some(offer_budget)) = (revision, offer_budget) else {
        return Err(ClaimNextError::OfferCorrupt { task_id });
    };
    if offer_budget > maximum_budget {
        return Ok(None);
    }
    Ok(Some(Candidate {
        task_id,
        revision,
        role_id: offer_role.to_owned(),
        offer_budget,
    }))
}

fn require_claimed_work(response: ClaimWorkResponse, candidate: &Candidate) -> Result<WorkView, ClaimNextError> {
    response
        .work
        .into_option()
        .filter(|work| {
            work.task_id.as_deref() == Some(candidate.task_id.as_str())
                && work.role_id.as_deref() == Some(candidate.role_id.as_str())
                && work.status.as_deref() == Some("claimed")
                && crate::channel_client::held_by_acting_agent(work)
                && work.revision.is_some_and(|revision| revision > candidate.revision)
                && work.offer_budget == Some(candidate.offer_budget)
                && work.claim_budget == Some(candidate.offer_budget)
                && work.fencing_token.is_some_and(|token| token > 0)
                && work.claim_expires_at_ms.is_some_and(|expiry| expiry > 0)
        })
        .ok_or_else(|| ClaimNextError::ClaimCorrupt {
            task_id: candidate.task_id.clone(),
        })
}

fn classify_rpc(error: PeerRpcClientError) -> PoolFault {
    match error {
        PeerRpcClientError::Reply(ReplyError::Service(service)) => match service.code().code() {
            Code::ABORTED => PoolFault::Conflict,
            Code::PERMISSION_DENIED | Code::UNAUTHENTICATED => PoolFault::Denied,
            Code::DEADLINE_EXCEEDED => PoolFault::TimedOut,
            Code::INTERNAL | Code::DATA_LOSS => PoolFault::Corrupt,
            _ => PoolFault::Failed,
        },
        PeerRpcClientError::Request(PeerRequestError::Transport(transport))
            if transport.kind() == async_nats::RequestErrorKind::TimedOut =>
        {
            PoolFault::TimedOut
        }
        PeerRpcClientError::Request(PeerRequestError::Transport(transport))
            if transport.kind() == async_nats::RequestErrorKind::NoResponders =>
        {
            PoolFault::Ambiguous
        }
        PeerRpcClientError::Reply(
            ReplyError::Decode(_) | ReplyError::ContentType { .. } | ReplyError::ErrorCode(_),
        ) => PoolFault::Corrupt,
        PeerRpcClientError::Encode(_) | PeerRpcClientError::Request(_) => PoolFault::Ambiguous,
    }
}
