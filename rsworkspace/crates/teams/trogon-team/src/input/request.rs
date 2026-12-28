use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    InputError, InputEvent, InputPhase, InputState, InputStreamId, UnixMillis, domain::validate_lifetime,
    events::InputRequested,
};

/// Inputs for [`RequestSessionInput`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct RequestSessionInputParams {
    pub stream: InputStreamId,
    pub now: UnixMillis,
    pub expires_at: UnixMillis,
}

/// Opens a fixed review-choice request. Exact retries are idempotent.
#[derive(Debug, Clone)]
pub struct RequestSessionInput {
    params: RequestSessionInputParams,
}

impl RequestSessionInput {
    pub fn new(params: RequestSessionInputParams) -> Self {
        Self { params }
    }

    pub fn stream(&self) -> &InputStreamId {
        &self.params.stream
    }

    pub fn now(&self) -> UnixMillis {
        self.params.now
    }

    pub fn expires_at(&self) -> UnixMillis {
        self.params.expires_at
    }
}

impl Decider for RequestSessionInput {
    type StreamId = InputStreamId;
    type State = InputState;
    type Event = InputEvent;
    type DecideError = InputError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.params.stream
    }

    fn decide(state: &InputState, command: &Self) -> Result<Decision<Self>, InputError> {
        let params = &command.params;
        validate_lifetime(params.now, params.expires_at)?;
        if !matches!(state.phase(), InputPhase::Missing) {
            state.require_scope(params.stream.scope())?;
            return Err(state.matching_request(params.now, params.expires_at));
        }
        Ok(Decision::event(InputEvent::Requested(InputRequested {
            scope: params.stream.scope().clone(),
            revision: 1,
            requested_at: params.now,
            expires_at: params.expires_at,
        })))
    }
}
