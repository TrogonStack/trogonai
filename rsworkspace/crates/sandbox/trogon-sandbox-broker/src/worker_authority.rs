//! Answers a worker asking which of the leases it holds are still its own, and ends the leases it reports lost.
//!
//! The request arrives on `sandbox.worker.authority.{worker_id}` (see
//! [`trogon_sandbox_protocol::subjects::worker_authority_check`]). Workers hold no
//! credential the broker can verify, so the answer is built to disclose
//! nothing the asker does not already have: only lease ids the request itself
//! lists are considered, and the broker answers only when the subject's worker
//! id equals the body's. The answer separates three cases: assigned to the
//! asker (`owned`, with its epoch), recorded but assigned elsewhere or
//! finished (`not_assigned`), and unknown to the broker (in neither list).
//!
//! Deployment requirement: each worker's NATS user must be allowed to publish
//! only on its own `sandbox.worker.authority.<worker_id>` subject. Without
//! that scoping one worker could ask about another worker's leases by naming
//! it in both the subject and the body.
//!
//! The same subject scoping is what lets a worker end a lease. Each `lost`
//! attempt must name the subject's worker, and it ends the lease only when the
//! durable attempt journal still runs exactly that attempt there: the lease
//! moves to Cancelling with reason Failed, and the broker's signed cleanup
//! follows once the reply is out. A request naming another worker in any lost
//! attempt, or carrying more than [`MAX_LOST_PER_REQUEST`], is not answered.
//!
//! A store failure is never answered as "owns nothing". The worker reads a
//! missing answer as a failed check and waits out its partition window, while
//! an empty answer would start freezing leases it should keep. A store failure
//! on a lost attempt answers `retry` for that attempt alone.

use std::sync::Arc;

use async_nats::Client;
use bytes::Bytes;
use futures::FutureExt;
use futures::future::{self, BoxFuture};
use tokio::time::Instant;
use tracing::warn;
use trogon_sandbox_contract::{
    LeaseRecord, LeaseStatus, LostLeaseAnswer, LostLeaseOutcome, OwnedLease, WorkerAuthorityRequest,
    WorkerAuthorityResponse, WorkerId,
};
use trogon_sandbox_protocol::subjects::parse_worker_authority_check;
use trogon_sandbox_protocol::{MAX_LEASES_PER_REQUEST, MAX_LOST_PER_REQUEST};

use crate::active_lease::ActiveLeaseStore;
use crate::constants::LOST_REPORT_BUDGET;
use crate::core::BrokerCore;

#[derive(Debug, Eq, PartialEq)]
pub enum AuthorityRefusal {
    /// The subject names no worker.
    BadSubject,
    /// The body, or one of its lost attempts, names a different worker than the subject.
    WorkerMismatch,
    TooManyLeases,
    /// The request reports more than [`MAX_LOST_PER_REQUEST`] lost attempts.
    TooManyLost,
    /// The lease store could not be read.
    Store(String),
}

/// Whether `request` may be answered for `subject_worker` at all.
pub fn check(subject_worker: &WorkerId, request: &WorkerAuthorityRequest) -> Result<(), AuthorityRefusal> {
    if &request.worker_id != subject_worker
        || request
            .lost
            .iter()
            .any(|identity| &identity.target.worker_id != subject_worker)
    {
        return Err(AuthorityRefusal::WorkerMismatch);
    }
    if request.lease_ids.len() > MAX_LEASES_PER_REQUEST {
        return Err(AuthorityRefusal::TooManyLeases);
    }
    if request.lost.len() > MAX_LOST_PER_REQUEST {
        return Err(AuthorityRefusal::TooManyLost);
    }
    Ok(())
}

/// The leases in `request` that `store` still assigns to `subject_worker`. Lost attempts are answered by
/// [`respond`].
pub async fn answer(
    store: &dyn ActiveLeaseStore,
    subject_worker: &WorkerId,
    request: &WorkerAuthorityRequest,
) -> Result<WorkerAuthorityResponse, AuthorityRefusal> {
    check(subject_worker, request)?;
    answer_owned(store, subject_worker, request).await
}

/// The owned and not-assigned leases of an already checked `request`.
async fn answer_owned(
    store: &dyn ActiveLeaseStore,
    subject_worker: &WorkerId,
    request: &WorkerAuthorityRequest,
) -> Result<WorkerAuthorityResponse, AuthorityRefusal> {
    let mut owned = Vec::new();
    let mut not_assigned = Vec::new();
    for lease_id in &request.lease_ids {
        let record = store
            .get(lease_id)
            .await
            .map_err(|error| AuthorityRefusal::Store(error.to_string()))?;
        match record {
            Some(record) if assigned_to(&record, subject_worker) => owned.push(OwnedLease {
                lease_id: lease_id.clone(),
                epoch: record.epoch,
            }),
            Some(record)
                if record.worker_id.is_none()
                    && !matches!(record.status, LeaseStatus::Released | LeaseStatus::Failed) => {}
            Some(_) => not_assigned.push(lease_id.clone()),
            None => {}
        }
    }
    Ok(WorkerAuthorityResponse {
        owned,
        not_assigned,
        lost: Vec::new(),
    })
}

/// A lost report that has work left after the reply. It resolves to the lease the report moved to Cancelling, if any,
/// for [`BrokerCore::finish_lost_lease`] to clean up.
pub type LostLeaseEnding<'a> = BoxFuture<'a, Option<LeaseRecord>>;

/// The whole answer to `request`, lost attempts first, and the reports with work left. The caller runs those to
/// completion whether or not it replies: a report's move may already be durable, and one that outlasted
/// [`LOST_REPORT_BUDGET`] is answered `retry` while it carries on.
pub async fn respond<'a>(
    broker: &'a BrokerCore,
    store: &dyn ActiveLeaseStore,
    subject_worker: &'a WorkerId,
    request: &'a WorkerAuthorityRequest,
) -> (
    Result<WorkerAuthorityResponse, AuthorityRefusal>,
    Vec<LostLeaseEnding<'a>>,
) {
    if let Err(refusal) = check(subject_worker, request) {
        return (Err(refusal), Vec::new());
    }
    let deadline = Instant::now() + LOST_REPORT_BUDGET;
    let mut lost = Vec::with_capacity(request.lost.len());
    let mut endings: Vec<LostLeaseEnding<'a>> = Vec::new();
    for identity in &request.lost {
        let mut report = broker.report_lost_lease(subject_worker, identity).boxed();
        let outcome = match tokio::time::timeout_at(deadline, report.as_mut()).await {
            Ok((outcome, record)) => {
                endings.extend(record.map(|record| future::ready(Some(record)).boxed()));
                outcome
            }
            Err(_) => {
                endings.push(report.map(|(_, record)| record).boxed());
                LostLeaseOutcome::Retry
            }
        };
        broker.metrics().record_lost_lease_report(outcome);
        lost.push(LostLeaseAnswer {
            identity: identity.clone(),
            outcome,
        });
    }
    let response = answer_owned(store, subject_worker, request).await.map(|mut response| {
        response.lost = lost;
        response
    });
    (response, endings)
}

/// An unrecorded owner grants no authority. Finished leases are never owned.
fn assigned_to(record: &LeaseRecord, worker: &WorkerId) -> bool {
    if matches!(record.status, LeaseStatus::Released | LeaseStatus::Failed) {
        return false;
    }
    record.worker_id.as_ref().is_some_and(|assigned| assigned == worker)
}

/// Serves one request message: decodes it, answers from `store` and `broker`, replies, then cleans up the leases
/// it ended. A request that cannot be answered gets no reply.
pub async fn serve(
    client: &Client,
    store: &Arc<dyn ActiveLeaseStore>,
    broker: &Arc<BrokerCore>,
    message: async_nats::Message,
) {
    let Some(reply) = message.reply else {
        return;
    };
    let Some(subject_worker) = parse_worker_authority_check(message.subject.as_str()) else {
        warn!(subject = %message.subject, "worker authority request on a malformed subject");
        return;
    };
    let request: WorkerAuthorityRequest = match serde_json::from_slice(&message.payload) {
        Ok(request) => request,
        Err(error) => {
            warn!(%error, "failed to decode WorkerAuthorityRequest");
            return;
        }
    };
    let (response, endings) = respond(broker, store.as_ref(), &subject_worker, &request).await;
    match response {
        Ok(response) => {
            if let Ok(payload) = serde_json::to_vec(&response) {
                let _ = client.publish(reply, Bytes::from(payload)).await;
            }
        }
        Err(refusal) => {
            warn!(worker_id = %subject_worker, ?refusal, "worker authority request not answered");
        }
    }
    future::join_all(endings.into_iter().map(|ending| async move {
        if let Some(record) = ending.await {
            broker.finish_lost_lease(record).await;
        }
    }))
    .await;
}

#[cfg(test)]
mod tests;
