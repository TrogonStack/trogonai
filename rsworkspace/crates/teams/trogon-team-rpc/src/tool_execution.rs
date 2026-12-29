//! Opt-in connector helper for one-use Session tool permission consume.
//!
//! Binds a trusted execution owner's immutable operation bytes, rechecks a
//! live execution lease around Consume, and dispatches a one-shot callback
//! only on an unambiguous matching consumed response. Get status never
//! authorizes execution. Conflict and lost replies fail closed without retry.
//! There is no raw ACP access and no permissive adapter.

mod approved_post;
mod owner;
mod view;

pub use approved_post::RegisteredChannelPost;
pub use owner::ExactToolExecutionOwner;
use view::{
    ApprovalProgress, BoundApproval, bind_for_consume, bind_trusted_identity, classify_approval, match_consumed,
    permission_view, validate_trusted,
};

use crate::constants::POLL;
use sha2::{Digest as _, Sha256};
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail, ensure};
use async_trait::async_trait;
use tokio::time::{Instant, sleep_until};
use trogonai_proto::peers::v1alpha1::AttachmentRef;
use trogonai_proto::teams::{
    ConsumeSessionToolPermissionRequest, GetSessionToolPermissionRequest, ProjectId,
    RequestSessionToolPermissionRequest, TeamId,
};

use crate::ToolPermissionRpcClient;

/// Project and Team scope for worker GetSessionToolPermission reads.
#[derive(Clone, Debug)]
pub struct ToolExecutionScope {
    pub project: ProjectId,
    pub team: TeamId,
}

/// Immutable dispatch payload from the trusted execution owner. The same
/// bytes are hashed for approval and passed to the executor on success.
/// Deliberately omits Debug and serialization to keep arguments private.
pub struct TrustedToolCall {
    identity: ExecutionIdentity,
    operation: Vec<u8>,
    arguments: Vec<u8>,
}

impl TrustedToolCall {
    pub fn new(
        operation_id: String,
        handoff_id: String,
        operation_name: String,
        operation: Vec<u8>,
        arguments: Vec<u8>,
    ) -> Result<Self> {
        ensure!(!operation.is_empty(), "missing operation bytes");
        let identity = ExecutionIdentity {
            operation_id,
            handoff_id,
            operation_name,
            operation_sha256: Sha256::digest(&operation).into(),
            arguments_sha256: Sha256::digest(&arguments).into(),
        };
        validate_trusted(&identity)?;
        Ok(Self {
            identity,
            operation,
            arguments,
        })
    }
}

#[derive(Clone)]
struct ExecutionIdentity {
    operation_id: String,
    handoff_id: String,
    operation_name: String,
    operation_sha256: [u8; 32],
    arguments_sha256: [u8; 32],
}

/// Live connector authority that must still hold immediately before and after Consume.
#[async_trait]
pub trait TrustedExecutionLease: Send + Sync {
    async fn recheck(&self, operation_id: &str) -> Result<()>;
}

struct AttachmentProof {
    peer_id: String,
    connector_id: String,
    generation: u64,
}

/// Request a one-use tool permission, wait for approve_once, consume exactly once,
/// and dispatch `on_consumed` only when the consumed RPC response matches the
/// trusted executor binding after a live lease recheck.
///
/// Denied, expired, withdrawn, conflicted, and lost replies fail closed. Get is
/// used only to observe approval readiness and never authorizes the callback.
pub async fn consume_one_use_tool_permission<L, F, Fut, T>(
    client: &ToolPermissionRpcClient,
    scope: &ToolExecutionScope,
    attachment: &AttachmentRef,
    call: TrustedToolCall,
    lease: &L,
    on_consumed: F,
) -> Result<T>
where
    L: TrustedExecutionLease,
    F: FnOnce(Vec<u8>, Vec<u8>) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let proof = attachment_proof(attachment)?;
    let trusted = &call.identity;
    lease
        .recheck(&trusted.operation_id)
        .await
        .map_err(|_| anyhow!("execution lease lost before request"))?;

    let opened = client
        .request_session_tool_permission(&RequestSessionToolPermissionRequest {
            handoff_id: Some(trusted.handoff_id.clone()),
            operation_id: Some(trusted.operation_id.clone()),
            peer_id: Some(proof.peer_id.clone()),
            connector_id: Some(proof.connector_id.clone()),
            generation: Some(proof.generation),
        })
        .await
        .map_err(|_| anyhow!("tool permission request denied or unavailable"))?;
    ensure!(opened.permission.is_set(), "missing session tool permission");
    let opened_view = permission_view(&opened.permission)?;
    bind_trusted_identity(opened_view, trusted)?;
    // Request may return the live pending or already-approved view; terminals fail closed.
    classify_approval(opened_view, now_ms()?)?;
    let request_id = opened_view.request_id.to_owned();
    let expires_at_ms = opened_view.expires_at_ms;

    let bound = await_approved(client, scope, &proof, trusted, &request_id, expires_at_ms).await?;

    lease
        .recheck(&trusted.operation_id)
        .await
        .map_err(|_| anyhow!("trusted execution lease lost before consume"))?;

    ensure!(
        now_ms()? < bound.expires_at_ms,
        "tool permission expired before consume"
    );
    // Exactly one Consume attempt. Conflict and lost replies never retry, and
    // must not fall back to authorizing from Get.
    let consumed = client
        .consume_session_tool_permission(&ConsumeSessionToolPermissionRequest {
            handoff_id: Some(trusted.handoff_id.clone()),
            operation_id: Some(trusted.operation_id.clone()),
            request_id: Some(bound.request_id.clone()),
            expected_revision: Some(bound.revision),
            peer_id: Some(proof.peer_id.clone()),
            connector_id: Some(proof.connector_id.clone()),
            generation: Some(proof.generation),
        })
        .await
        .map_err(|_| anyhow!("tool permission consume denied, conflicted, or unavailable"))?;

    lease
        .recheck(&trusted.operation_id)
        .await
        .map_err(|_| anyhow!("trusted execution lease lost after consume"))?;

    ensure!(consumed.permission.is_set(), "missing consumed tool permission");
    let consumed_view = permission_view(&consumed.permission)?;
    match_consumed(consumed_view, trusted, &bound)?;
    ensure!(
        now_ms()? < bound.expires_at_ms,
        "tool permission expired before dispatch"
    );
    on_consumed(call.operation, call.arguments).await
}

async fn await_approved(
    client: &ToolPermissionRpcClient,
    scope: &ToolExecutionScope,
    proof: &AttachmentProof,
    trusted: &ExecutionIdentity,
    request_id: &str,
    expires_at_ms: u64,
) -> Result<BoundApproval> {
    let remaining = expires_at_ms.saturating_sub(now_ms()?);
    let deadline = Instant::now()
        + Duration::from_millis(remaining.min(trogon_team::tool_permission::TOOL_PERMISSION_MAX_LIFETIME_MS));
    loop {
        if Instant::now() >= deadline {
            bail!("tool permission timed out");
        }
        let now = now_ms()?;
        if expires_at_ms <= now {
            bail!("tool permission expired");
        }
        let observed = tokio::time::timeout_at(
            deadline,
            client.get_session_tool_permission(&GetSessionToolPermissionRequest {
                project_id: scope.project.clone().into(),
                team_id: scope.team.clone().into(),
                handoff_id: Some(trusted.handoff_id.clone()),
                operation_id: Some(trusted.operation_id.clone()),
                peer_id: Some(proof.peer_id.clone()),
                connector_id: Some(proof.connector_id.clone()),
                generation: Some(proof.generation),
            }),
        )
        .await
        .map_err(|_| anyhow!("tool permission timed out"))?
        .map_err(|_| anyhow!("tool permission read denied or unavailable"))?;
        ensure!(observed.permission.is_set(), "missing session tool permission");
        let view = permission_view(&observed.permission)?;
        ensure!(view.expires_at_ms == expires_at_ms, "changed tool permission expiry");
        bind_trusted_identity(view, trusted)?;
        ensure!(view.request_id == request_id, "stale tool permission response");
        let now = now_ms()?;
        match classify_approval(view, now)? {
            ApprovalProgress::Pending => {
                sleep_until(deadline.min(Instant::now() + POLL)).await;
            }
            ApprovalProgress::Approved => {
                return bind_for_consume(view, trusted, request_id, now);
            }
        }
    }
}

fn attachment_proof(attachment: &AttachmentRef) -> Result<AttachmentProof> {
    let peer_id = attachment
        .peer_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("missing peer ID"))?
        .to_owned();
    let connector_id = attachment
        .connector_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("missing connector ID"))?
        .to_owned();
    let generation = attachment
        .generation
        .filter(|value| *value > 0)
        .ok_or_else(|| anyhow!("missing attachment generation"))?;
    Ok(AttachmentProof {
        peer_id,
        connector_id,
        generation,
    })
}

fn now_ms() -> Result<u64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| anyhow!("invalid host clock"))?
        .as_millis();
    u64::try_from(millis).map_err(|_| anyhow!("invalid host clock"))
}
