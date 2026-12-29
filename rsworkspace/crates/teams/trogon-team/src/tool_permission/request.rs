use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    AgentId, ToolPermissionError, ToolPermissionEvent, ToolPermissionPhase, ToolPermissionState,
    ToolPermissionStreamId, UnixMillis, domain::require_agent, domain::validate_lifetime,
    events::ToolPermissionRequested,
};

/// Inputs for [`RequestToolPermission`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct RequestToolPermissionParams {
    pub stream: ToolPermissionStreamId,
    pub agent_id: AgentId,
    pub now: UnixMillis,
    pub expires_at: UnixMillis,
}

/// Opens one exact tool-call permission request. Exact retries are idempotent.
#[derive(Debug, Clone)]
pub struct RequestToolPermission {
    params: RequestToolPermissionParams,
}

impl RequestToolPermission {
    pub fn new(params: RequestToolPermissionParams) -> Self {
        Self { params }
    }

    pub fn stream(&self) -> &ToolPermissionStreamId {
        &self.params.stream
    }

    pub fn agent_id(&self) -> &AgentId {
        &self.params.agent_id
    }

    pub fn now(&self) -> UnixMillis {
        self.params.now
    }

    pub fn expires_at(&self) -> UnixMillis {
        self.params.expires_at
    }
}

impl Decider for RequestToolPermission {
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
        require_agent(params.stream.scope(), &params.agent_id)?;
        validate_lifetime(params.now, params.expires_at)?;
        if !matches!(state.phase(), ToolPermissionPhase::Missing) {
            state.require_scope(params.stream.scope())?;
            return Err(state.matching_request(params.now, params.expires_at));
        }
        Ok(Decision::event(ToolPermissionEvent::Requested(
            ToolPermissionRequested {
                scope: params.stream.scope().clone(),
                revision: 1,
                requested_at: params.now,
                expires_at: params.expires_at,
            },
        )))
    }
}
