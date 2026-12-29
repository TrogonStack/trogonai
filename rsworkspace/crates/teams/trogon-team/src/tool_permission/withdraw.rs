use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    AgentId, AttachmentId, CallerId, ToolPermissionError, ToolPermissionEvent, ToolPermissionPhase,
    ToolPermissionState, ToolPermissionStreamId, UnixMillis, domain::require_agent, events::ToolPermissionWithdrawn,
};

/// Owner withdrawal after attachment loss. Retries keep scope and expected revision.
#[derive(Debug, Clone)]
pub struct WithdrawToolPermission {
    stream: ToolPermissionStreamId,
    expected_revision: NonZeroU64,
    agent_id: AgentId,
    caller_id: CallerId,
    attachment_id: AttachmentId,
    now: UnixMillis,
}

impl WithdrawToolPermission {
    pub fn new(
        stream: ToolPermissionStreamId,
        expected_revision: NonZeroU64,
        agent_id: AgentId,
        caller_id: CallerId,
        attachment_id: AttachmentId,
        now: UnixMillis,
    ) -> Self {
        Self {
            stream,
            expected_revision,
            agent_id,
            caller_id,
            attachment_id,
            now,
        }
    }

    pub fn agent_id(&self) -> &AgentId {
        &self.agent_id
    }

    pub fn caller_id(&self) -> &CallerId {
        &self.caller_id
    }

    pub fn attachment_id(&self) -> &AttachmentId {
        &self.attachment_id
    }
}

impl Decider for WithdrawToolPermission {
    type StreamId = ToolPermissionStreamId;
    type State = ToolPermissionState;
    type Event = ToolPermissionEvent;
    type DecideError = ToolPermissionError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &ToolPermissionState, command: &Self) -> Result<Decision<Self>, ToolPermissionError> {
        let scope = command.stream.scope();
        require_agent(scope, &command.agent_id)?;
        if command.caller_id != scope.caller_id {
            return Err(ToolPermissionError::WrongCaller);
        }
        if command.attachment_id != scope.attachment_id {
            return Err(ToolPermissionError::WrongAttachment);
        }
        match state.phase() {
            ToolPermissionPhase::Withdrawn { .. } => {
                state.require_scope(scope)?;
                state.require_original_expected(command.expected_revision)?;
                return Err(state.matching_withdrawal());
            }
            ToolPermissionPhase::Pending { requested_at, .. } => {
                state.require_scope(scope)?;
                // Attachment loss may close the request even after wall-clock expiry.
                if command.now < *requested_at {
                    return Err(ToolPermissionError::InvalidExpiry);
                }
            }
            ToolPermissionPhase::Approved {
                decided_at,
                requested_at,
                ..
            } => {
                state.require_scope(scope)?;
                // May cancel an unused approve-once before consume; still monotonic.
                if command.now < *requested_at || command.now < *decided_at {
                    return Err(ToolPermissionError::InvalidExpiry);
                }
            }
            ToolPermissionPhase::Missing => return Err(ToolPermissionError::MissingPermission),
            ToolPermissionPhase::Denied { .. } | ToolPermissionPhase::Consumed { .. } => {
                state.require_scope(scope)?;
                return Err(ToolPermissionError::AlreadyTerminal);
            }
        }
        let revision = state.next_revision(&command.stream, command.expected_revision)?;
        Ok(Decision::event(ToolPermissionEvent::Withdrawn(
            ToolPermissionWithdrawn {
                scope: scope.clone(),
                revision,
                withdrawn_at: command.now,
            },
        )))
    }
}
