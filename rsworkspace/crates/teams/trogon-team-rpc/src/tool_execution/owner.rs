//! Inventory-backed owner for one exact Session tool call.
//!
//! Registers a [`ProvisionedToolOperation`] only after its digests match the
//! local operation and argument bytes the executor will use. Pins that
//! revision on the original inventory handle and rechecks the live record
//! around Consume. Scope and attachment come from the trusted operation.

use std::future::Future;

use anyhow::{Result, anyhow, ensure};
use async_trait::async_trait;
use sha2::{Digest as _, Sha256};
use trogon_team_nats::{ProvisionedToolOperation, ToolOperationInventory};
use trogonai_proto::peers::v1alpha1::AttachmentRef;
use trogonai_proto::teams::{ProjectId, TeamId};

use crate::ToolPermissionRpcClient;

use super::{ToolExecutionScope, TrustedExecutionLease, TrustedToolCall, consume_one_use_tool_permission};

/// Binds one dispatch to a live inventory record and the original local bytes.
pub struct ExactToolExecutionOwner {
    inventory: ToolOperationInventory,
    operation: ProvisionedToolOperation,
    revision: u64,
    operation_bytes: Vec<u8>,
    argument_bytes: Vec<u8>,
}

impl ExactToolExecutionOwner {
    /// Verify digests against local bytes, then provision and pin the revision.
    pub async fn register(
        inventory: ToolOperationInventory,
        operation: ProvisionedToolOperation,
        operation_bytes: Vec<u8>,
        argument_bytes: Vec<u8>,
    ) -> Result<Self> {
        check_digests(&operation, &operation_bytes, &argument_bytes)?;
        let revision = inventory
            .provision(&operation)
            .await
            .map_err(|_| anyhow!("tool operation provision denied or unavailable"))?;
        ensure!(revision > 0, "missing tool operation revision");
        Ok(Self {
            inventory,
            operation,
            revision,
            operation_bytes,
            argument_bytes,
        })
    }

    /// Attach to the exact receipt supplied by the execution owner. The
    /// connector needs only read access and cannot create a missing record.
    pub(crate) async fn attach(
        inventory: ToolOperationInventory,
        operation_id: &str,
        revision: std::num::NonZeroU64,
        operation_bytes: Vec<u8>,
        argument_bytes: Vec<u8>,
    ) -> Result<Self> {
        let (operation, current) = inventory
            .resolve(operation_id)
            .await
            .map_err(|_| anyhow!("tool operation missing or unavailable"))?;
        ensure!(current == revision.get(), "tool operation revision mismatch");
        check_digests(&operation, &operation_bytes, &argument_bytes)?;
        Ok(Self {
            inventory,
            operation,
            revision: current,
            operation_bytes,
            argument_bytes,
        })
    }

    pub(crate) fn operation(&self) -> &ProvisionedToolOperation {
        &self.operation
    }

    /// Request, wait, consume once, and dispatch only the pinned local bytes.
    pub async fn execute<F, Fut, T>(mut self, client: &ToolPermissionRpcClient, on_consumed: F) -> Result<T>
    where
        F: FnOnce(Vec<u8>, Vec<u8>) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let operation_id = self
            .operation
            .operation_id()
            .map_err(|_| anyhow!("invalid tool operation identity"))?;
        let call = TrustedToolCall::new(
            operation_id,
            self.operation.handoff_id.clone(),
            self.operation.operation_name.clone(),
            std::mem::take(&mut self.operation_bytes),
            std::mem::take(&mut self.argument_bytes),
        )?;
        let scope = self.scope();
        let attachment = self.attachment();
        consume_one_use_tool_permission(client, &scope, &attachment, call, &self, on_consumed).await
    }

    fn scope(&self) -> ToolExecutionScope {
        ToolExecutionScope {
            project: ProjectId {
                value: self.operation.project_id.clone(),
            },
            team: TeamId {
                value: Some(self.operation.team_id.clone()),
            },
        }
    }

    fn attachment(&self) -> AttachmentRef {
        AttachmentRef {
            peer_id: Some(self.operation.peer_id.clone()),
            connector_id: Some(self.operation.connector_id.clone()),
            generation: Some(self.operation.generation),
        }
    }
}

#[async_trait]
impl TrustedExecutionLease for ExactToolExecutionOwner {
    async fn recheck(&self, operation_id: &str) -> Result<()> {
        let expected = self
            .operation
            .operation_id()
            .map_err(|_| anyhow!("invalid tool operation identity"))?;
        ensure!(operation_id == expected, "operation lease lost");
        let (record, revision) = self
            .inventory
            .resolve(operation_id)
            .await
            .map_err(|_| anyhow!("execution lease lost"))?;
        ensure!(
            record == self.operation && revision == self.revision,
            "operation lease lost"
        );
        Ok(())
    }
}

fn digest_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn check_digests(operation: &ProvisionedToolOperation, operation_bytes: &[u8], argument_bytes: &[u8]) -> Result<()> {
    ensure!(!operation_bytes.is_empty(), "missing operation bytes");
    ensure!(
        digest_hex(operation_bytes) == operation.operation_digest,
        "operation digest mismatch"
    );
    ensure!(
        digest_hex(argument_bytes) == operation.arguments_digest,
        "argument digest mismatch"
    );
    Ok(())
}
