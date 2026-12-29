use super::ProvisionedToolOperation;
use std::num::NonZeroU64;
use trogon_team::tool_permission::{
    AgentId, AttachmentId, CallerId, ManagedSessionId, NativeSessionId, ToolCallId, ToolPermissionScope,
    ToolPermissionStreamId,
};
use trogon_team_service::TeamServiceError as Error;

impl ProvisionedToolOperation {
    /// Bind a human grant to this exact handoff, reserved attachment and call.
    /// The operation id includes the handoff so two identically numbered calls
    /// on different handoffs cannot use each other's decision.
    pub fn permission_scope(&self) -> Result<ToolPermissionScope, Error> {
        let id = self.operation_id()?;
        let invalid = |_| Error::InvalidInput;
        let scope = ToolPermissionScope {
            tenant_id: self.tenant_id.clone(),
            project_id: self.project_id.clone(),
            team_id: self.team_id.clone(),
            agent_id: AgentId::new(&self.agent_id).map_err(invalid)?,
            agent_revision: NonZeroU64::new(self.agent_revision).ok_or(Error::InvalidInput)?,
            managed_session_id: ManagedSessionId::new(&self.managed_session_id).map_err(invalid)?,
            native_session_id: NativeSessionId::new(&self.native_session_id).map_err(invalid)?,
            caller_id: CallerId::new(&self.caller_id).map_err(invalid)?,
            attachment_id: AttachmentId::new(format!("{}.{}", self.attachment_id, id)).map_err(invalid)?,
            reserved_turn: NonZeroU64::new(self.reserved_turn).ok_or(Error::InvalidInput)?,
            tool_call_id: ToolCallId::new(&self.tool_call_id).map_err(invalid)?,
            operation_digest: digest(&self.operation_digest)?,
            arguments_digest: digest(&self.arguments_digest)?,
        };
        ToolPermissionStreamId::try_from(scope.clone()).map_err(invalid)?;
        Ok(scope)
    }
}

fn digest(value: &str) -> Result<[u8; 32], Error> {
    let mut bytes = [0u8; 32];
    hex::decode_to_slice(value, &mut bytes).map_err(|_| Error::InvalidInput)?;
    Ok(bytes)
}
