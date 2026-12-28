use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    InputError, InputEvent, InputPhase, InputState, InputStreamId, PersonId, SessionInputDecision, UnixMillis,
    events::InputAnswered,
};

/// Inputs for [`AnswerSessionInput`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct AnswerSessionInputParams {
    pub stream: InputStreamId,
    pub expected_revision: NonZeroU64,
    pub person_id: PersonId,
    pub authorized: bool,
    pub decision: SessionInputDecision,
    pub now: UnixMillis,
}

/// Records one authorized Person choice or decline. Exact retries are idempotent.
#[derive(Debug, Clone)]
pub struct AnswerSessionInput {
    params: AnswerSessionInputParams,
}

impl AnswerSessionInput {
    pub fn new(params: AnswerSessionInputParams) -> Self {
        Self { params }
    }

    pub fn person_id(&self) -> &PersonId {
        &self.params.person_id
    }

    pub fn decision(&self) -> SessionInputDecision {
        self.params.decision
    }
}

impl Decider for AnswerSessionInput {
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
        if !params.authorized {
            return Err(InputError::UnauthorizedPerson);
        }
        match state.phase() {
            InputPhase::Answered { .. } => {
                state.require_scope(params.stream.scope())?;
                state.require_original_expected(params.expected_revision)?;
                return Err(state.matching_answer(&params.person_id, params.decision));
            }
            InputPhase::Pending { .. } => {
                state.require_scope(params.stream.scope())?;
                // Later clocks must not resurrect an expired pending request.
                state.require_live_pending(params.now)?;
            }
            InputPhase::Missing => return Err(InputError::MissingInput),
            InputPhase::Withdrawn { .. } => {
                state.require_scope(params.stream.scope())?;
                return Err(InputError::AlreadyTerminal);
            }
        }
        let revision = state.next_revision(&params.stream, params.expected_revision)?;
        Ok(Decision::event(InputEvent::Answered(InputAnswered {
            scope: params.stream.scope().clone(),
            revision,
            person_id: params.person_id.clone(),
            decision: params.decision,
            decided_at: params.now,
        })))
    }
}
