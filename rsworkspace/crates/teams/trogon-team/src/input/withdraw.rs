use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    AttachmentId, CallerId, InputError, InputEvent, InputPhase, InputState, InputStreamId, UnixMillis,
    events::InputWithdrawn,
};

/// Owner withdrawal after attachment loss. Retries keep scope and expected revision.
#[derive(Debug, Clone)]
pub struct WithdrawSessionInput {
    stream: InputStreamId,
    expected_revision: NonZeroU64,
    caller_id: CallerId,
    attachment_id: AttachmentId,
    now: UnixMillis,
}

impl WithdrawSessionInput {
    pub fn new(
        stream: InputStreamId,
        expected_revision: NonZeroU64,
        caller_id: CallerId,
        attachment_id: AttachmentId,
        now: UnixMillis,
    ) -> Self {
        Self {
            stream,
            expected_revision,
            caller_id,
            attachment_id,
            now,
        }
    }

    pub fn caller_id(&self) -> &CallerId {
        &self.caller_id
    }

    pub fn attachment_id(&self) -> &AttachmentId {
        &self.attachment_id
    }
}

impl Decider for WithdrawSessionInput {
    type StreamId = InputStreamId;
    type State = InputState;
    type Event = InputEvent;
    type DecideError = InputError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &InputState, command: &Self) -> Result<Decision<Self>, InputError> {
        let scope = command.stream.scope();
        if command.caller_id != scope.caller_id {
            return Err(InputError::WrongCaller);
        }
        if command.attachment_id != scope.attachment_id {
            return Err(InputError::WrongAttachment);
        }
        match state.phase() {
            InputPhase::Withdrawn { .. } => {
                state.require_scope(scope)?;
                state.require_original_expected(command.expected_revision)?;
                return Err(state.matching_withdrawal());
            }
            InputPhase::Pending { .. } => {
                state.require_scope(scope)?;
                // Attachment loss may close the request even after wall-clock expiry.
            }
            InputPhase::Missing => return Err(InputError::MissingInput),
            InputPhase::Answered { .. } => {
                state.require_scope(scope)?;
                return Err(InputError::AlreadyTerminal);
            }
        }
        let revision = state.next_revision(&command.stream, command.expected_revision)?;
        Ok(Decision::event(InputEvent::Withdrawn(InputWithdrawn {
            scope: scope.clone(),
            revision,
            withdrawn_at: command.now,
        })))
    }
}
