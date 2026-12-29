//! Single-use channel dispatch from a trusted executor with read-only inventory access.

use std::num::NonZeroU64;

use anyhow::{Result, anyhow, ensure};
use buffa::Message as _;
use trogon_team::{ChannelScope, IdempotencyKey};
use trogon_team_nats::{ProvisionedToolOperation, ToolOperationInventory};
use trogonai_proto::teams::{PostToChannelRequest, PostToChannelResponse};

use super::{BoundRpcClient, ChannelRpcClient, TEAM_TOOL_PERMISSION_SERVICE_NAME, ToolPermissionRpcClient};
use crate::ExactToolExecutionOwner;

const OPERATION: &str = "post_to_channel";

impl ChannelRpcClient {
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
        let owner = ExactToolExecutionOwner::attach(
            inventory,
            operation_id,
            revision,
            OPERATION.as_bytes().to_vec(),
            request.encode_to_vec(),
        )
        .await?;
        let config = self.inner.requester.config();
        check_post(
            owner.operation(),
            broker_account,
            config.account().tenant().as_str(),
            config.caller().as_str(),
            &request,
        )?;
        let tools = ToolPermissionRpcClient {
            inner: BoundRpcClient {
                service: TEAM_TOOL_PERMISSION_SERVICE_NAME,
                ..self.inner.clone()
            },
        };
        owner
            .execute(&tools, move |_, arguments| async move {
                ensure!(arguments == request.encode_to_vec(), "channel arguments changed");
                self.post_to_channel(&request)
                    .await
                    .map_err(|_| anyhow!("channel post outcome unknown"))
            })
            .await
    }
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
