use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use trogon_sandbox_contract::{
    ExtendLeaseTimeoutRequest, ExtendLeaseTimeoutResponse, LeaseError, LeaseGranted, LeaseId, LeaseRequest,
    LeaseResponse, NetworkPolicy, NetworkPolicyUpdateRequest, NetworkPolicyUpdateResponse, OperationId, SandboxTags,
    SdkFeature, UpdateLeaseTagsRequest, UpdateLeaseTagsResponse,
};
use trogon_sandbox_protocol::subjects;

use crate::constants::QUICK_VERB_TIMEOUT;
use crate::{ClientError, SandboxClient};

impl SandboxClient {
    /// Asks the broker for a lease, waiting up to `timeout` in all. A broker
    /// that answers the sandbox is still launching is asked again; so is one
    /// that answers the name is held by a lease still being provisioned or
    /// being woken, unless the request is a durable create, whose operation
    /// keeps that answer. See [`Self::ask_until_launched`].
    pub async fn lease(&self, request: &LeaseRequest, timeout: Duration) -> Result<LeaseGranted, ClientError> {
        match self
            .ask_until_launched(
                subjects::LEASE_REQUEST,
                request,
                timeout,
                request.operation_id.is_none(),
            )
            .await?
        {
            (LeaseResponse::Granted(granted), retried) => {
                let created = retried || granted.created.is_created();
                self.checked_grant(request, granted, created).await
            }
            (LeaseResponse::Denied(error), _) => Err(ClientError::Denied(error)),
        }
    }

    /// Sends `request` to `subject` and, while the broker answers the sandbox
    /// is still launching or, with `retry_held_name`, the requested name is
    /// held by a lease still being provisioned or being woken, sends the same
    /// request again, idempotency key included, after a delay with jitter,
    /// until another answer arrives or `timeout` runs out. Also says whether it asked again
    /// after a launching answer: a grant reached that way reads as existing,
    /// though this call started it.
    pub(crate) async fn ask_until_launched<R: serde::Serialize + Sync>(
        &self,
        subject: &str,
        request: &R,
        timeout: Duration,
        retry_held_name: bool,
    ) -> Result<(LeaseResponse, bool), ClientError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut retried = false;
        let mut wait = timeout;
        loop {
            let response = self.send::<_, LeaseResponse>(subject, request, wait).await?;
            let (delay, launching) = match &response {
                LeaseResponse::Denied(LeaseError::LeaseLaunching { retry_after_ms, .. }) => {
                    (jittered(*retry_after_ms), true)
                }
                // Another request's lease holds the name while it is
                // provisioned; once it runs or is gone, asking again gets it
                // or creates a new one. This call started neither.
                LeaseResponse::Denied(LeaseError::NameConflict { .. }) if retry_held_name => {
                    (jittered(crate::constants::NAME_CONFLICT_RETRY_MS), false)
                }
                // The name's lease is suspended and being woken; once it runs,
                // asking again gets it back.
                LeaseResponse::Denied(LeaseError::LeaseWaking { retry_after_ms, .. }) if retry_held_name => {
                    (jittered(*retry_after_ms), false)
                }
                _ => return Ok((response, retried)),
            };
            if tokio::time::Instant::now() + delay >= deadline {
                return Ok((response, retried));
            }
            retried |= launching;
            tokio::time::sleep(delay).await;
            wait = deadline.saturating_duration_since(tokio::time::Instant::now());
        }
    }

    /// `granted`, unless the request required a CPU time limit the grant does
    /// not confirm; a lease this call `created` without it is cancelled.
    async fn checked_grant(
        &self,
        request: &LeaseRequest,
        granted: LeaseGranted,
        created: bool,
    ) -> Result<LeaseGranted, ClientError> {
        if let Some(requirements) = request
            .required_capabilities
            .as_ref()
            .filter(|r| r.needs_cpu_time_limit.is_required())
            && !granted
                .capabilities
                .iter()
                .any(|f| f == SdkFeature::CpuTimeLimit.as_str())
        {
            if created {
                let _ = self
                    .call_bytes(
                        &subjects::lease_cancel(&granted.lease_id),
                        Vec::new(),
                        QUICK_VERB_TIMEOUT,
                    )
                    .await;
                return Err(crate::TransportError::UnconfirmedCapabilityCleanup {
                    lease_id: granted.lease_id,
                }
                .into());
            }
            return Err(ClientError::Denied(LeaseError::NoWorkerSatisfiesCapabilities {
                requirements: Box::new(requirements.clone()),
            }));
        }
        Ok(granted)
    }

    /// Creates (or restores, when the image is a snapshot) as a durable
    /// operation. The same operation id again replays the first grant instead
    /// of creating a second sandbox, and a lost reply does not lose the lease.
    /// `None` behaves exactly like [`Self::lease`].
    pub async fn lease_with_operation(
        &self,
        request: &LeaseRequest,
        operation_id: Option<OperationId>,
        timeout: Duration,
    ) -> Result<LeaseGranted, ClientError> {
        match operation_id {
            None => self.lease(request, timeout).await,
            Some(operation_id) => {
                let mut request = request.clone();
                request.operation_id = Some(operation_id);
                self.lease(&request, timeout).await
            }
        }
    }

    /// Cancels `lease_id`, preserving resumable state. The cancel is fire and forget: a lost message is not an
    /// error.
    pub async fn cancel(&self, lease_id: &LeaseId) -> Result<(), ClientError> {
        let subject = subjects::lease_cancel(lease_id);
        let _ = self
            .bus
            .request(&subject, Bytes::new(), QUICK_VERB_TIMEOUT, self.build_auth_headers())
            .await;
        Ok(())
    }

    /// Fully replaces `lease_id`'s tag set with `tags` (not a merge).
    pub async fn update_tags(&self, lease_id: &LeaseId, tags: SandboxTags) -> Result<(), ClientError> {
        let request = UpdateLeaseTagsRequest {
            lease_id: lease_id.clone(),
            tags,
        };
        match self
            .send(&subjects::lease_tags_update(lease_id), &request, QUICK_VERB_TIMEOUT)
            .await?
        {
            UpdateLeaseTagsResponse::Applied => Ok(()),
            UpdateLeaseTagsResponse::Denied(error) => Err(ClientError::Denied(error)),
        }
    }

    /// Replaces `lease_id`'s egress `network_policy` in place, without
    /// restarting or re-provisioning the underlying sandbox.
    pub async fn update_network_policy(
        &self,
        lease_id: &LeaseId,
        network_policy: NetworkPolicy,
    ) -> Result<(), ClientError> {
        let request = NetworkPolicyUpdateRequest {
            lease_id: lease_id.clone(),
            network_policy,
        };
        match self
            .send(
                &subjects::lease_network_policy_update(lease_id),
                &request,
                QUICK_VERB_TIMEOUT,
            )
            .await?
        {
            NetworkPolicyUpdateResponse::Applied => Ok(()),
            NetworkPolicyUpdateResponse::Denied(error) => Err(ClientError::Denied(error)),
        }
    }

    /// Extends `lease_id`'s wall-clock deadline by `additional_seconds` without restarting it.
    pub async fn extend_timeout(&self, lease_id: &LeaseId, additional_seconds: u32) -> Result<SystemTime, ClientError> {
        let request = ExtendLeaseTimeoutRequest {
            lease_id: lease_id.clone(),
            additional_seconds,
        };
        match self
            .send(&subjects::lease_extend_timeout(lease_id), &request, QUICK_VERB_TIMEOUT)
            .await?
        {
            ExtendLeaseTimeoutResponse::Extended { new_deadline } => Ok(new_deadline),
            ExtendLeaseTimeoutResponse::Denied(error) => Err(ClientError::Denied(error)),
        }
    }
}

/// `retry_after_ms` spread over half to one and a half times its value, so
/// callers told to come back together do not.
fn jittered(retry_after_ms: u64) -> Duration {
    let random = RandomState::new().build_hasher().finish();
    let base = retry_after_ms.max(1);
    Duration::from_millis(base / 2 + random % base)
}
