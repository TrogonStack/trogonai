mod page;

#[cfg(test)]
mod tests;

use buffa::Message;
use trogon_team::WorkPhase;
use trogon_team_nats::{RoleAssignment, WorkApi, WorkJetStreamStore, WorkListError, WorkView};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::{EligibleWork, ListEligibleWorkRequest, ListEligibleWorkResponse};

use super::super::{Host, constants::RESERVATION_SCAN_LIMIT, directory::Member};
use page::{parse_page, select_page};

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

pub(in crate::handoff) async fn reserved_budget(
    api: &WorkApi<WorkJetStreamStore>,
    grant: &RoleAssignment,
    now: u64,
) -> Result<u64, Error> {
    api.reserved_budget(grant, now, RESERVATION_SCAN_LIMIT)
        .await
        .map_err(scan_error)
}

pub(in crate::handoff) async fn list_eligible(
    api: &WorkApi<WorkJetStreamStore>,
    grant: &RoleAssignment,
    now: u64,
    body: &[u8],
    host: &Host,
    member: &Member,
) -> Result<Vec<u8>, Error> {
    let request = ListEligibleWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
    if request.project_id.as_option().map(|id| id.value.as_str()) != Some(grant.project_id.as_str())
        || request.team_id.value.as_deref() != Some(grant.team_id.as_str())
    {
        return Err(Error::Denied);
    }
    let mode = parse_page(request.page_size, request.after_task_id)?;
    // Reservation capacity still inspects the full retained window even when
    // the reply returns only one keyset page of visible offers.
    let offers = api
        .list_eligible(grant, now, RESERVATION_SCAN_LIMIT)
        .await
        .map_err(scan_error)?;
    let page = select_page(&offers, mode, |view| view.stream.scope().task_id.as_str())?;
    let head = if page.views.is_empty() {
        None
    } else {
        host.private_head(member).await?
    };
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
    let (role, budget, correlation) = match view.phase() {
        WorkPhase::Offered {
            role,
            budget,
            correlation,
            ..
        }
        | WorkPhase::Claimed {
            role,
            offer_budget: budget,
            correlation,
            ..
        } => (role, budget, correlation),
        _ => return Err(Error::InvalidHistory),
    };
    Ok(EligibleWork {
        task_id: Some(view.stream.scope().task_id.as_str().to_owned()),
        revision: Some(view.revision().ok_or(Error::InvalidHistory)?),
        role_id: Some(role.as_str().to_owned()),
        offer_budget: Some(budget.get()),
        private_request_ready: (head == Some(correlation.as_str())).then_some(true),
    })
}

// Discovery never prepares content. Recheck the sender and operator controls
// before indicating a match. PrepareBatch independently enforces the FIFO head.
impl Host {
    async fn private_head(&self, member: &Member) -> Result<Option<String>, Error> {
        let Some(request) = next_request(member) else {
            return Ok(None);
        };
        let sender_id = request
            .metadata()
            .sender_peer_id
            .as_deref()
            .ok_or(Error::InvalidHistory)?;
        let id = request.message_id().as_str();
        let _guard = self.preparation.read().await;
        let directory = self.direct_directory(&member.binding).await?;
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
    let now = chrono::Utc::now();
    let head = if let Some(batch) = history
        .state()
        .batches
        .iter()
        .find(|batch| !batch.acknowledged_at.is_set())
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
