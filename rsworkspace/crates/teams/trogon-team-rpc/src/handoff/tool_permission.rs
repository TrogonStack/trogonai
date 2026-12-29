//! Human authorization for one independently registered tool call.
mod person;
mod view;
mod worker;

use async_nats::jetstream;
use sha2::{Digest as _, Sha256};
use std::num::NonZeroU32;
use trogon_decider_runtime::CommandId;
use trogon_peer::TrustedPeerOwner;
use trogon_team::tool_permission::{ToolPermissionStreamId, UnixMillis};
use trogon_team_nats::{AcpSessionInventory, SessionToolGrants, SessionToolPermissions, ToolOperationInventory};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::TenantId;

use super::{Host, session_input::Proof};

pub(super) struct Tools {
    operations: ToolOperationInventory,
    sessions: AcpSessionInventory,
    grants: SessionToolGrants,
    history: SessionToolPermissions,
}

#[derive(PartialEq, Eq)]
struct Operation {
    stream: ToolPermissionStreamId,
    handoff_id: String,
    id: String,
    request_id: String,
    name: String,
    expires_at_ms: u64,
    revision: u64,
    session_revision: u64,
}

fn now() -> Result<UnixMillis, Error> {
    u64::try_from(chrono::Utc::now().timestamp_millis())
        .map(UnixMillis::new)
        .map_err(|_| Error::Unavailable)
}

impl Host {
    pub(crate) fn tool_permissions_enabled(&self) -> bool {
        self.tools.is_some()
    }

    pub(crate) async fn with_tool_permissions(
        mut self,
        js: jetstream::Context,
        capacity: NonZeroU32,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            self.access.requires_runtime_inventory(),
            "tool permissions require independent Session and Team inventory"
        );
        let tenant = TenantId {
            value: self.tenant.as_str().to_owned(),
        };
        self.tools = Some(Box::new(Tools {
            operations: ToolOperationInventory::open(&js).await?,
            sessions: AcpSessionInventory::open(&js).await?,
            grants: SessionToolGrants::open(&js, tenant).await?,
            history: SessionToolPermissions::open(js, self.tenant.as_str(), capacity).await?,
        }));
        Ok(self)
    }

    // Reuse the live handoff reservation checks. Review choices and delivery
    // approval do not authorize this operation.
    async fn live_tool(
        &self,
        team: &str,
        id: &str,
        operation: &str,
        worker: Option<(&TrustedPeerOwner, &Proof)>,
    ) -> Result<Operation, Error> {
        let tools = self.tools.as_ref().ok_or(Error::NotFound)?;
        let (record, revision) = tools.operations.resolve(operation).await?;
        if record.tenant_id != self.tenant.as_str()
            || record.project_id != self.project.value
            || record.team_id != team
            || record.handoff_id != id
        {
            return Err(Error::Denied);
        }
        let reserved = self.live_reservation(team, id, worker).await?;
        let actual = reserved.stream.scope();
        let (session, session_revision) = tools
            .sessions
            .resolve(&record.tenant_id, actual.caller_id.as_str())
            .await?;
        if record.broker_account != session.broker_account
            || record.agent_id != actual.agent_id.as_str()
            || record.agent_revision != session.agent_revision
            || record.managed_session_id != actual.managed_session_id.as_str()
            || record.native_session_id != session.native_session_id
            || record.installation_id != session.installation_id
            || record.caller_id != actual.caller_id.as_str()
            || record.peer_id != reserved.attachment.peer_id().as_str()
            || record.connector_id != reserved.attachment.connector_id().as_str()
            || record.generation != reserved.attachment.generation()
            || record.reserved_turn != reserved.attempt
            || record.attachment_id != hex::encode(Sha256::digest(actual.attachment_id.as_str().as_bytes()))
            || record.expires_at_ms > session.expires_at_ms
        {
            return Err(Error::Denied);
        }
        let stream = ToolPermissionStreamId::try_from(record.permission_scope()?).map_err(|_| Error::InvalidHistory)?;
        let request_id = CommandId::derive(
            &uuid::Uuid::NAMESPACE_OID,
            format!("team-tool-permission/{}", stream.as_ref()).as_bytes(),
        )
        .as_uuid()
        .simple()
        .to_string();
        Ok(Operation {
            stream,
            handoff_id: id.to_owned(),
            id: operation.to_owned(),
            request_id,
            name: record.operation_name,
            expires_at_ms: record.expires_at_ms,
            revision,
            session_revision,
        })
    }
}
