use buffa::Message;
use trogon_team::WorkPhase;
use trogon_team_nats::{RoleAssignment, WorkApi, WorkJetStreamStore, WorkListError, WorkView};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::{EligibleWork, ListEligibleWorkRequest, ListEligibleWorkResponse};

use super::super::constants::WORK_SCAN_LIMIT;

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
    api.reserved_budget(grant, now, super::super::constants::RESERVATION_SCAN_LIMIT)
        .await
        .map_err(scan_error)
}

pub(in crate::handoff) async fn list_eligible(
    api: &WorkApi<WorkJetStreamStore>,
    grant: &RoleAssignment,
    now: u64,
    body: &[u8],
) -> Result<Vec<u8>, Error> {
    let request = ListEligibleWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
    if request.project_id.as_option().map(|id| id.value.as_str()) != Some(grant.project_id.as_str())
        || request.team_id.value.as_deref() != Some(grant.team_id.as_str())
    {
        return Err(Error::Denied);
    }
    let offers = api
        .list_eligible(grant, now, WORK_SCAN_LIMIT)
        .await
        .map_err(scan_error)?
        .iter()
        .map(summary)
        .collect::<Result<_, _>>()?;
    Ok(ListEligibleWorkResponse { offers }.encode_to_vec())
}

// Listing never releases a prior holder, fencing token, correlation or evidence.
fn summary(view: &WorkView) -> Result<EligibleWork, Error> {
    let (role, budget) = match view.phase() {
        WorkPhase::Offered { role, budget, .. }
        | WorkPhase::Claimed {
            role,
            offer_budget: budget,
            ..
        } => (role, budget),
        _ => return Err(Error::InvalidHistory),
    };
    Ok(EligibleWork {
        task_id: Some(view.stream.scope().task_id.as_str().to_owned()),
        revision: Some(view.revision().ok_or(Error::InvalidHistory)?),
        role_id: Some(role.as_str().to_owned()),
        offer_budget: Some(budget.get()),
    })
}
