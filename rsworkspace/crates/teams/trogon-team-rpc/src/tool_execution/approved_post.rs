//! Single-use channel dispatch from a trusted executor with read-only inventory access.

use std::num::NonZeroU64;

use anyhow::{Result, anyhow, ensure};
use buffa::Message as _;
use trogon_team::{ChannelScope, IdempotencyKey};
use trogon_team_nats::{ProvisionedToolOperation, ToolOperationInventory};
use trogonai_proto::peers::v1alpha1 as peer;
use trogonai_proto::teams::{PostToChannelRequest, PostToChannelResponse};

use super::ExactToolExecutionOwner;
use crate::constants::POST_TO_CHANNEL as OPERATION;
use crate::{ChannelRpcClient, ToolPermissionRpcClient};

/// Opaque binding of one registered channel post to a trusted requester.
///
/// Preparation attaches and checks only. Dispatch alone opens review and posts.
/// Deliberately omits Debug and field access so operation bytes stay private.
pub struct RegisteredChannelPost<'a> {
    client: &'a ChannelRpcClient,
    tools: ToolPermissionRpcClient,
    owner: ExactToolExecutionOwner,
    request: PostToChannelRequest,
}

impl ChannelRpcClient {
    /// Attach a registered channel post and verify actor, scope, and request.
    /// Performs no permission request, consume, or channel write.
    pub async fn prepare_registered_post(
        &self,
        inventory: ToolOperationInventory,
        broker_account: &str,
        operation_id: &str,
        revision: NonZeroU64,
        request: PostToChannelRequest,
    ) -> Result<RegisteredChannelPost<'_>> {
        let owner = ExactToolExecutionOwner::attach(
            inventory,
            operation_id,
            revision,
            OPERATION.as_bytes().to_vec(),
            request.encode_to_vec(),
        )
        .await?;
        let (config, tools) = self.tool_permission_binding();
        check_post(
            owner.operation(),
            broker_account,
            config.account().tenant().as_str(),
            config.caller().as_str(),
            &request,
        )?;
        Ok(RegisteredChannelPost {
            client: self,
            tools,
            owner,
            request,
        })
    }

    /// Request human review for an independently registered channel post.
    /// Use the same authenticated requester for review and dispatch. Keep the
    /// enrolled attachment alive separately. A lost reply requires reconciliation.
    pub async fn post_after_approval(
        &self,
        inventory: ToolOperationInventory,
        broker_account: &str,
        operation_id: &str,
        revision: NonZeroU64,
        request: PostToChannelRequest,
    ) -> Result<PostToChannelResponse> {
        self.prepare_registered_post(inventory, broker_account, operation_id, revision, request)
            .await?
            .dispatch()
            .await
    }
}

impl RegisteredChannelPost<'_> {
    /// Deny unless the attached operation names this native Session and handoff.
    pub(crate) fn require_turn(&self, native_session: &str, handoff: &str) -> anyhow::Result<()> {
        check_turn(self.owner.operation(), native_session, handoff)
    }

    /// Deny unless the attached operation names this live reservation.
    pub(crate) fn require_reservation(&self, attachment: &peer::AttachmentRef, attempt: u64) -> anyhow::Result<()> {
        check_reservation(self.owner.operation(), attachment, attempt)
    }

    /// Report success to the requesting Session only for a complete receipt.
    pub(crate) async fn post_for_session(self) -> Result<()> {
        let expected = self
            .request
            .expected_revision
            .and_then(|rev| rev.checked_add(1))
            .ok_or_else(|| anyhow!("invalid channel revision"))?;
        let receipt = self.dispatch().await?;
        check_receipt(expected, receipt)
    }

    /// Request, wait, consume once, then post the pinned request bytes.
    async fn dispatch(self) -> Result<PostToChannelResponse> {
        let Self {
            client,
            tools,
            owner,
            request,
        } = self;
        owner
            .execute(&tools, move |_, arguments| async move {
                ensure!(arguments == request.encode_to_vec(), "channel arguments changed");
                client
                    .post_to_channel(&request)
                    .await
                    .map_err(|_| anyhow!("channel post outcome unknown"))
            })
            .await
    }
}

fn check_receipt(expected: u64, receipt: PostToChannelResponse) -> Result<()> {
    ensure!(
        receipt.revision == Some(expected)
            && receipt
                .message_id
                .is_some_and(|id| trogon_team::MessageId::new(id).is_ok()),
        "channel post outcome unknown"
    );
    Ok(())
}

fn check_turn(operation: &ProvisionedToolOperation, native_session: &str, handoff: &str) -> Result<()> {
    ensure!(
        operation.native_session_id == native_session && operation.handoff_id == handoff,
        "channel turn mismatch"
    );
    Ok(())
}

fn check_reservation(
    operation: &ProvisionedToolOperation,
    attachment: &peer::AttachmentRef,
    attempt: u64,
) -> Result<()> {
    ensure!(
        attachment.peer_id.as_deref() == Some(operation.peer_id.as_str())
            && attachment.connector_id.as_deref() == Some(operation.connector_id.as_str())
            && attachment.generation == Some(operation.generation)
            && operation.reserved_turn == attempt
            && attempt > 0,
        "channel reservation mismatch"
    );
    Ok(())
}

fn check_post(
    operation: &ProvisionedToolOperation,
    broker_account: &str,
    tenant: &str,
    caller: &str,
    request: &PostToChannelRequest,
) -> Result<()> {
    ensure!(operation.broker_account == broker_account, "broker account mismatch");
    ensure!(
        operation.tenant_id == tenant && operation.caller_id == caller,
        "channel actor mismatch"
    );
    ensure!(operation.operation_name == OPERATION, "unexpected operation");
    ensure!(
        request.project_id.value == operation.project_id
            && request.team_id.value.as_deref() == Some(operation.team_id.as_str()),
        "channel scope mismatch"
    );
    ChannelScope::new(
        tenant,
        &operation.project_id,
        &operation.team_id,
        request.channel_id.as_deref().unwrap_or_default(),
    )?;
    IdempotencyKey::new(request.request_id.as_deref().unwrap_or_default())?;
    ensure!(
        request.expected_revision.is_some_and(|rev| rev > 0),
        "missing channel revision"
    );
    ensure!(
        request
            .text
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty() && text.len() <= 2048),
        "invalid post text"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
