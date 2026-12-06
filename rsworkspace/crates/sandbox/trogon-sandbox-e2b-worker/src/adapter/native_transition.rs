use std::future::Future;

use trogon_sandbox_contract::{FreezeAction, LeaseId};

use super::{E2bProviderError, E2bWorkerProvider, LeaseAccess, PauseOwnership};
use crate::api::ApiError;
use crate::assignments::AssignmentsError;

impl E2bWorkerProvider {
    /// All callers hold the per-lease gate. A targeted assignment can be adopted
    /// by another process, so only its durable KV revision can release the fence.
    pub(super) async fn native_transition<T>(
        &self,
        lease_id: &LeaseId,
        sandbox: &str,
        action: FreezeAction,
        send: impl Future<Output = Result<T, ApiError>>,
    ) -> Result<T, E2bProviderError> {
        let identity = {
            let active = self.active.lock().await;
            let lease = active.get(lease_id.as_str()).ok_or(AssignmentsError::LacksOwnership)?;
            if lease.access != LeaseAccess::Ready || lease.sandbox_id != sandbox {
                return Err(AssignmentsError::NativeIdentityChanged.into());
            }
            lease.assignment.clone()
        };
        let Some(identity) = identity else {
            // Legacy untargeted leases cannot be adopted by a replacement worker.
            return Ok(send.await?);
        };
        let claim = self.assignments.begin_transition(&identity, sandbox, action).await?;
        let result = send.await;
        if matches!(result, Err(ApiError::Transport(_) | ApiError::Unavailable { .. })) {
            if let Some(lease) = self.active.lock().await.get_mut(lease_id.as_str()) {
                lease.access = LeaseAccess::UnsettledTransition;
            }
        } else {
            self.assignments.finish_transition(claim).await?;
        }
        Ok(result?)
    }

    pub(super) async fn set_pause(&self, lease_id: &LeaseId, pause: PauseOwnership) {
        if let Some(held) = self.active.lock().await.get_mut(lease_id.as_str()) {
            held.pause = pause;
        }
    }

    pub(super) async fn native_pause(
        &self,
        lease_id: &LeaseId,
        sandbox: &str,
        ownership: PauseOwnership,
    ) -> Result<(), E2bProviderError> {
        self.native_transition(lease_id, sandbox, FreezeAction::Pause, async {
            self.set_pause(lease_id, ownership).await;
            self.api.pause_sandbox(sandbox).await
        })
        .await
    }

    /// A running observation cannot establish that a request in flight will never land.
    pub(super) async fn pause_observation_allowed(&self, lease_id: &LeaseId, sandbox: &str) -> bool {
        let identity = {
            let active = self.active.lock().await;
            let Some(lease) = active.get(lease_id.as_str()) else {
                return false;
            };
            if lease.access != LeaseAccess::Ready || lease.sandbox_id != sandbox {
                return false;
            }
            lease.assignment.clone()
        };
        let Some(identity) = identity else {
            return true;
        };
        matches!(self.assignments.load(&identity).await, Ok(Some(assignment)) if assignment.transition.is_none() && assignment.sandbox_id.as_deref() == Some(sandbox))
    }

    pub(crate) async fn has_unsettled_transition(&self, lease_id: &LeaseId) -> bool {
        self.active
            .lock()
            .await
            .get(lease_id.as_str())
            .is_some_and(|lease| lease.access == LeaseAccess::UnsettledTransition)
    }
}
