use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    AgentId, AttachmentId, CallerId, ToolPermissionError, ToolPermissionEvent, ToolPermissionPhase,
    ToolPermissionState, ToolPermissionStreamId, UnixMillis, domain::require_agent, events::ToolPermissionConsumed,
};

/// Inputs for [`ConsumeToolPermission`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct ConsumeToolPermissionParams {
    pub stream: ToolPermissionStreamId,
    pub expected_revision: NonZeroU64,
    pub agent_id: AgentId,
    pub caller_id: CallerId,
    pub attachment_id: AttachmentId,
    pub now: UnixMillis,
}

/// Consumes one unused approve-once decision. Exact retries are idempotent.
///
/// The Decider records only the durable consume fact. The host must recheck live
/// authority before acting on this outcome.
#[derive(Debug, Clone)]
pub struct ConsumeToolPermission {
    params: ConsumeToolPermissionParams,
}

impl ConsumeToolPermission {
    pub fn new(params: ConsumeToolPermissionParams) -> Self {
        Self { params }
    }

    pub fn agent_id(&self) -> &AgentId {
        &self.params.agent_id
    }

    pub fn caller_id(&self) -> &CallerId {
        &self.params.caller_id
    }

    pub fn attachment_id(&self) -> &AttachmentId {
        &self.params.attachment_id
    }
}

impl Decider for ConsumeToolPermission {
    type StreamId = ToolPermissionStreamId;
    type State = ToolPermissionState;
    type Event = ToolPermissionEvent;
    type DecideError = ToolPermissionError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.params.stream
    }

    fn decide(state: &ToolPermissionState, command: &Self) -> Result<Decision<Self>, ToolPermissionError> {
        let params = &command.params;
        let scope = params.stream.scope();
        require_agent(scope, &params.agent_id)?;
        if params.caller_id != scope.caller_id {
            return Err(ToolPermissionError::WrongCaller);
        }
        if params.attachment_id != scope.attachment_id {
            return Err(ToolPermissionError::WrongAttachment);
        }
        match state.phase() {
            ToolPermissionPhase::Consumed { expires_at, .. } => {
                state.require_scope(scope)?;
                state.require_original_expected(params.expected_revision)?;
                // Expired approvals must never authorize a second call via Idempotent.
                if *expires_at <= params.now {
                    return Err(ToolPermissionError::Expired);
                }
                return Err(state.matching_consume());
            }
            ToolPermissionPhase::Approved { decided_at, .. } => {
                state.require_scope(scope)?;
                state.require_live_approved(params.now)?;
                if params.now < *decided_at {
                    return Err(ToolPermissionError::InvalidExpiry);
                }
            }
            ToolPermissionPhase::Missing => return Err(ToolPermissionError::MissingPermission),
            ToolPermissionPhase::Pending { .. } => {
                state.require_scope(scope)?;
                return Err(ToolPermissionError::NotApproved);
            }
            ToolPermissionPhase::Denied { .. } | ToolPermissionPhase::Withdrawn { .. } => {
                state.require_scope(scope)?;
                return Err(ToolPermissionError::AlreadyTerminal);
            }
        }
        let revision = state.next_revision(&params.stream, params.expected_revision)?;
        Ok(Decision::event(ToolPermissionEvent::Consumed(ToolPermissionConsumed {
            scope: scope.clone(),
            revision,
            consumed_at: params.now,
        })))
    }
}
