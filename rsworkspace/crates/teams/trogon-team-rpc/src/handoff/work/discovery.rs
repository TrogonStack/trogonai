mod page;
mod worker_match;

#[cfg(test)]
mod tests;

use buffa::Message;
use trogon_peer::{AttachmentRef, ConnectorId, PeerId, guard_live_attachment};
use trogon_team::WorkPhase;
use trogon_team_nats::{RoleAssignment, WorkApi, WorkJetStreamStore, WorkLimit, WorkListError, WorkView};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::{ClaimPrivateWorkRequest, EligibleWork, ListEligibleWorkRequest, ListEligibleWorkResponse};

use super::super::{Host, constants::RESERVATION_SCAN_LIMIT, directory::Member};
use super::Context;
use super::error::rejected;
use super::request::Request;
use page::{parse_page, select_page};
use worker_match::offer_terms;

fn scan_error(err: WorkListError) -> Error {
    match err {
        WorkListError::InvalidScope => Error::Denied,
        WorkListError::Overflow | WorkListError::HistoryLimit => Error::HistoryLimit,
        WorkListError::Subject | WorkListError::UnsafeHistory(_) | WorkListError::InvalidHistory => {
            Error::InvalidHistory
        }
        WorkListError::StreamInfo(_) | WorkListError::Unavailable => Error::Unavailable,
    }
}

pub(in crate::handoff) async fn has_offer(
    api: &WorkApi<WorkJetStreamStore>,
    project: &str,
    team: &str,
    id: &str,
) -> Result<bool, Error> {
    api.has_offer_for(project, team, id, RESERVATION_SCAN_LIMIT)
        .await
        .map_err(scan_error)
}

pub(in crate::handoff) async fn reserved_budget(
    api: &WorkApi<WorkJetStreamStore>,
    grant: &RoleAssignment,
    now: u64,
) -> Result<u64, Error> {
    api.reserved_budget(grant, now, RESERVATION_SCAN_LIMIT)
        .await
        .map_err(scan_error)
}

pub(in crate::handoff) struct Capacity<'a> {
    api: &'a WorkApi<WorkJetStreamStore>,
    limit: Option<&'a WorkLimit>,
}

impl<'a> Capacity<'a> {
    pub(in crate::handoff) fn new(api: &'a WorkApi<WorkJetStreamStore>, limit: Option<&'a WorkLimit>) -> Self {
        Self { api, limit }
    }

    // At the ceiling an existing reservation may renew, but a new claim
    // must also fit the count limit. A cut below current usage blocks both.
    pub(in crate::handoff) async fn remaining(&self, grant: &RoleAssignment, now: u64) -> Result<Option<u64>, Error> {
        let Some(limit) = self.limit else {
            let reserved = reserved_budget(self.api, grant, now).await?;
            return grant
                .claim_capacity
                .checked_sub(reserved)
                .map(Some)
                .ok_or(Error::Denied);
        };
        let usage = self
            .api
            .reservations(grant, now, RESERVATION_SCAN_LIMIT)
            .await
            .map_err(scan_error)?;
        if limit.expires_at <= now {
            return Err(Error::Denied);
        }
        let agent = grant
            .claim_capacity
            .checked_sub(usage.agent_units)
            .ok_or(Error::Denied)?;
        let team = usage.remaining(limit).ok_or(Error::Denied)?;
        Ok((team > 0).then_some(agent.min(team)))
    }
}

pub(in crate::handoff) async fn list_eligible(
    capacity: Capacity<'_>,
    grant: &RoleAssignment,
    now: u64,
    body: &[u8],
    host: &Host,
    member: &Member,
    context: &Context,
) -> Result<Vec<u8>, Error> {
    let request = ListEligibleWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
    if request.project_id.as_option().map(|id| id.value.as_str()) != Some(grant.project_id.as_str())
        || request.team_id.value.as_deref() != Some(grant.team_id.as_str())
    {
        return Err(Error::Denied);
    }
    let mode = parse_page(request.page_size, request.after_task_id)?;
    let criteria = request.worker_match.as_option().map(worker_match::parse).transpose()?;
    // Reservation capacity still inspects the full retained window even when
    // the reply returns only one keyset page of visible offers.
    let offers = match capacity.limit {
        Some(limit) => {
            capacity
                .api
                .list_eligible_with_limits(grant, now, RESERVATION_SCAN_LIMIT, limit)
                .await
        }
        None => capacity.api.list_eligible(grant, now, RESERVATION_SCAN_LIMIT).await,
    }
    .map_err(scan_error)?;
    // Private-bound offers are visible only to the exact Session Peer pin.
    // Filter before pagination so pages never expose another Agent's work.
    let eligibility = context.agent_eligibility().ok_or(Error::Denied)?;
    // Ordinary offers use only the Work stream. Keep those visible even
    // when this Session cannot process another private request.
    let private_capacity = member.can_claim_private_request();
    let mut offers = offers
        .into_iter()
        .filter(|view| private_capacity || view.snapshot.private_recipient.is_none())
        .filter(|view| super::require_private_access(view.snapshot.private_recipient.as_ref(), eligibility).is_ok())
        .collect::<Vec<_>>();
    // A private worker needs the FIFO head before slicing. Other callers
    // only need it to annotate a nonempty response.
    let mut head = None;
    if let Some(criteria) = &criteria {
        if criteria.private_ready && !offers.is_empty() {
            head = host.private_head(member).await?;
        }
        offers.retain(|view| criteria.matches(view, head.as_deref()));
    }
    let page = select_page(&offers, mode, |view| view.stream.scope().task_id.as_str())?;
    if head.is_none() && !page.views.is_empty() {
        head = host.private_head(member).await?;
    }
    let offers = page
        .views
        .iter()
        .map(|view| summary(view, head.as_deref()))
        .collect::<Result<_, _>>()?;
    Ok(ListEligibleWorkResponse {
        offers,
        next_after_task_id: page.next_after_task_id,
    }
    .encode_to_vec())
}

// Listing never releases a prior holder, fencing token, correlation or evidence.
fn summary(view: &WorkView, head: Option<&str>) -> Result<EligibleWork, Error> {
    let (role, budget, correlation) = offer_terms(view).ok_or(Error::InvalidHistory)?;
    Ok(EligibleWork {
        task_id: Some(view.stream.scope().task_id.as_str().to_owned()),
        revision: Some(view.revision().ok_or(Error::InvalidHistory)?),
        role_id: Some(role.to_owned()),
        offer_budget: Some(budget),
        private_only: view.snapshot.private_recipient.as_ref().map(|_| true),
        private_request_ready: (head == Some(correlation)).then_some(true),
    })
}

// The host holds claim admission and exclusive preparation from reloading
// the member through dispatch. Only the checked nested claim can be appended.
pub(in crate::handoff) async fn claim_private(
    host: &Host,
    api: &WorkApi<WorkJetStreamStore>,
    member: &Member,
    context: &Context,
    body: &[u8],
) -> Result<Vec<u8>, Error> {
    let private = ClaimPrivateWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
    let claim = private.claim.into_option().ok_or(Error::InvalidInput)?;
    let request = Request::claim(claim, context.scope())?;
    let attachment = AttachmentRef::new(
        PeerId::parse(private.peer_id.unwrap_or_default()).map_err(|_| Error::InvalidInput)?,
        ConnectorId::new(private.connector_id.unwrap_or_default()).map_err(|_| Error::InvalidInput)?,
        private.generation.unwrap_or_default(),
    )
    .map_err(|_| Error::InvalidInput)?;
    let eligibility = context.agent_eligibility().ok_or(Error::Denied)?;
    let view = api.get(&request.stream).await.map_err(rejected)?;
    super::authorize_read(&view, eligibility, context.now())?;
    let correlation = match view.phase() {
        WorkPhase::Offered { correlation, .. } => correlation,
        WorkPhase::Claimed {
            correlation,
            expires_at,
            ..
        } if *expires_at <= context.now() => correlation,
        _ => return Err(Error::Conflict),
    };
    // An expired final claim cannot be reclaimed between scheduler passes.
    // A manually issued offer can also be pinned. Verify issuance before
    // applying the automatic retry budget.
    if view
        .fencing_token()
        .is_some_and(|fence| fence.get() >= trogon_team::PRIVATE_WORK_ATTEMPT_LIMIT)
        && api
            .automatic_work(&request.stream, correlation.as_str())
            .await
            .map_err(rejected)?
            .is_some()
    {
        return Err(Error::Conflict);
    }
    let head = host.active_private_head(member).await?;
    if head.as_deref() != Some(correlation.as_str()) {
        return Err(Error::Denied);
    }
    guard_live_attachment(
        member.history.state(),
        member.binding.identity.owner(),
        &attachment,
        chrono::Utc::now(),
    )
    .map_err(|_| Error::Denied)?;
    super::dispatch_request(api, context, "ClaimPrivateWork", request).await
}

// Discovery never prepares content. Recheck the sender and operator controls
// before indicating a match. PrepareBatch independently enforces the FIFO head.
impl Host {
    async fn private_head(&self, member: &Member) -> Result<Option<String>, Error> {
        let _guard = self.preparation.read().await;
        self.active_private_head(member).await
    }

    /// Active non-reply FIFO head that is still route-allowed for this member.
    ///
    /// The caller holds the preparation lock.
    async fn active_private_head(&self, member: &Member) -> Result<Option<String>, Error> {
        let Some(request) = next_request(member) else {
            return Ok(None);
        };
        let sender_id = request
            .metadata()
            .sender_peer_id
            .as_deref()
            .ok_or(Error::InvalidHistory)?;
        let id = request.message_id().as_str();
        let directory = self.direct_directory(&member.binding).await?;
        // The reservation scan can outlive a heartbeat. Confirm the current
        // head and its wait condition against the same directory as the sender.
        let current = directory
            .target(member.id().as_str())
            .filter(|m| m.binding == member.binding)
            .ok_or(Error::Denied)?;
        if next_request(current).map(|request| request.message_id().as_str()) != Some(id) {
            return Ok(None);
        }
        if !directory
            .target(sender_id)
            .is_some_and(|sender| sender.binding.collaboration == member.binding.collaboration)
        {
            return Ok(None);
        }
        let control = self
            .controls
            .read(&self.project.value, &member.binding.team, id)
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok((control.status == "active").then(|| id.to_owned()))
    }
}

fn next_request(member: &Member) -> Option<&trogon_peer::IntakenMessage> {
    let history = &member.history;
    if !member.can_claim_private_request() || history.state().awaiting_human() {
        return None;
    }
    let now = chrono::Utc::now();
    let head = if let Some(batch) = history
        .state()
        .batches
        .iter()
        .find(|batch| history.state().batch_pending(batch))
    {
        let [id] = batch.message_ids.as_slice() else {
            return None;
        };
        history.inbox().find(|record| record.message_id().as_str() == id)?
    } else {
        history
            .inbox()
            .filter(|record| {
                !record.entry().disposition.is_set() && record.accepted_at() <= now && now < record.expires_at()
            })
            .min_by_key(|record| record.entry().intake_ordinal)?
    };
    (head.metadata().reply_to_message_id.is_none() && head.expires_at() > now).then_some(head)
}
