//! Complementary fresh Sender/Recipient orchestration for preissued handoffs.

#[cfg(test)]
mod tests;

use std::future::Future;

use tokio_util::sync::CancellationToken;
use trogon_secrets_client::TenantAccount;
use trogon_session_store::SessionKey;
use trogon_team_rpc::{DirectAssignment, ExpectedAssignment};

use super::{MonitoredHandoff, MonitoredSessionWriterError};
use crate::provider_connection::session_rpc::{HandoffRole, PreissuedAssignment};

/// Inspectable active role for one side of a preissued pair.
enum FreshRole<'a> {
    Sender(&'a DirectAssignment),
    Recipient(&'a PreissuedAssignment),
}

pub(super) fn require_preissued_pair<O>(
    left: &MonitoredHandoff<'_, O>,
    right: &MonitoredHandoff<'_, O>,
) -> Result<(), MonitoredSessionWriterError> {
    let (left_turn, left_role) = require_worker_pins(left)?;
    let (right_turn, right_role) = require_worker_pins(right)?;
    if left_turn == right_turn {
        return Err(MonitoredSessionWriterError::Pair);
    }
    require_pair_shape(
        (left.lease.tenant(), &left.assignment.scope.key, left_role),
        (right.lease.tenant(), &right.assignment.scope.key, right_role),
    )
}

fn require_worker_pins<'a, O>(
    handoff: &'a MonitoredHandoff<'_, O>,
) -> Result<(uuid::Uuid, FreshRole<'a>), MonitoredSessionWriterError> {
    let (review, role) = match &handoff.role {
        HandoffRole::Sender { review, assignment, .. } => (review, FreshRole::Sender(assignment)),
        HandoffRole::Recipient { review, assignment, .. } => (review, FreshRole::Recipient(assignment)),
        HandoffRole::RecoverSender { .. } => return Err(MonitoredSessionWriterError::Pair),
    };
    let scope = &handoff.assignment.scope;
    if review.turn_id.is_nil()
        || review.broker.as_str() != scope.tenant.as_str()
        || handoff.assignment.launch.attempt != handoff.assignment.access.attempt
        || handoff.lease.tenant() != &scope.tenant
        || handoff.assignment.launch.tenant != scope.tenant
        || handoff.assignment.launch.key != scope.key
        || handoff.assignment.access.tenant != scope.tenant
        || handoff.assignment.access.key != scope.key
    {
        return Err(MonitoredSessionWriterError::Pair);
    }
    Ok((review.turn_id, role))
}

fn expected_pin(assignment: &PreissuedAssignment) -> &ExpectedAssignment {
    match assignment {
        PreissuedAssignment::Autonomous(pin) | PreissuedAssignment::SignedReview(pin) => pin,
    }
}

fn require_pair_shape(
    left: (&TenantAccount, &SessionKey, FreshRole<'_>),
    right: (&TenantAccount, &SessionKey, FreshRole<'_>),
) -> Result<(), MonitoredSessionWriterError> {
    let (left_tenant, left_key, left_role) = left;
    let (right_tenant, right_key, right_role) = right;
    if left_tenant != right_tenant || left_key == right_key {
        return Err(MonitoredSessionWriterError::Pair);
    }
    match (left_role, right_role) {
        (FreshRole::Sender(sender), FreshRole::Recipient(recipient))
        | (FreshRole::Recipient(recipient), FreshRole::Sender(sender)) => {
            if sender.shares_route_with(expected_pin(recipient)) {
                Ok(())
            } else {
                Err(MonitoredSessionWriterError::Pair)
            }
        }
        (FreshRole::Sender(_), FreshRole::Sender(_)) | (FreshRole::Recipient(_), FreshRole::Recipient(_)) => {
            Err(MonitoredSessionWriterError::Pair)
        }
    }
}

pub(super) async fn confirm_both(
    left: impl Future<Output = Result<Option<()>, MonitoredSessionWriterError>>,
    right: impl Future<Output = Result<Option<()>, MonitoredSessionWriterError>>,
    shutdown: CancellationToken,
    left_stop: CancellationToken,
    right_stop: CancellationToken,
) -> Result<Option<()>, MonitoredSessionWriterError> {
    tokio::pin!(left);
    tokio::pin!(right);
    tokio::select! {
        biased;
        () = shutdown.cancelled() => {
            left_stop.cancel();
            right_stop.cancel();
            let _ = tokio::join!(&mut left, &mut right);
            Ok(None)
        }
        result = &mut left => settle_first(result, &mut right, &right_stop).await,
        result = &mut right => settle_first(result, &mut left, &left_stop).await,
    }
}

async fn settle_first(
    first: Result<Option<()>, MonitoredSessionWriterError>,
    sibling: &mut (impl Future<Output = Result<Option<()>, MonitoredSessionWriterError>> + Unpin),
    sibling_stop: &CancellationToken,
) -> Result<Option<()>, MonitoredSessionWriterError> {
    match first {
        Ok(Some(())) => sibling.await,
        Ok(None) => {
            sibling_stop.cancel();
            let _ = sibling.await;
            Ok(None)
        }
        Err(error) => {
            sibling_stop.cancel();
            let _ = sibling.await;
            Err(error)
        }
    }
}
