use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    PersonId, ToolPermissionDecision, ToolPermissionError, ToolPermissionEvent, ToolPermissionPhase,
    ToolPermissionState, ToolPermissionStreamId, UnixMillis, events::ToolPermissionDecided,
};

/// Inputs for [`DecideToolPermission`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct DecideToolPermissionParams {
    pub stream: ToolPermissionStreamId,
    pub expected_revision: NonZeroU64,
    pub person_id: PersonId,
    pub authorized: bool,
    pub decision: ToolPermissionDecision,
    pub now: UnixMillis,
}

/// Records one authorized Person approve-once or deny. Exact retries are idempotent.
#[derive(Debug, Clone)]
pub struct DecideToolPermission {
    params: DecideToolPermissionParams,
}

impl DecideToolPermission {
    pub fn new(params: DecideToolPermissionParams) -> Self {
        Self { params }
    }

    pub fn person_id(&self) -> &PersonId {
        &self.params.person_id
    }

    pub fn decision(&self) -> ToolPermissionDecision {
        self.params.decision
    }
}

impl Decider for DecideToolPermission {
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
        if !params.authorized {
            return Err(ToolPermissionError::UnauthorizedPerson);
        }
        match state.phase() {
            ToolPermissionPhase::Approved { .. } | ToolPermissionPhase::Denied { .. } => {
                state.require_scope(params.stream.scope())?;
                state.require_original_expected(params.expected_revision)?;
                return Err(state.matching_decision(&params.person_id, params.decision));
            }
            ToolPermissionPhase::Pending { requested_at, .. } => {
                state.require_scope(params.stream.scope())?;
                // Later clocks must not resurrect an expired pending request.
                state.require_live_pending(params.now)?;
                if params.now < *requested_at {
                    return Err(ToolPermissionError::InvalidExpiry);
                }
            }
            ToolPermissionPhase::Missing => return Err(ToolPermissionError::MissingPermission),
            ToolPermissionPhase::Withdrawn { .. } | ToolPermissionPhase::Consumed { .. } => {
                state.require_scope(params.stream.scope())?;
                return Err(ToolPermissionError::AlreadyTerminal);
            }
        }
        let revision = state.next_revision(&params.stream, params.expected_revision)?;
        Ok(Decision::event(ToolPermissionEvent::Decided(ToolPermissionDecided {
            scope: params.stream.scope().clone(),
            revision,
            person_id: params.person_id.clone(),
            decision: params.decision,
            decided_at: params.now,
        })))
    }
}
