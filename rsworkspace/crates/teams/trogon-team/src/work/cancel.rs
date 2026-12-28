use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    CallerId, FencingToken, UnixMillis, WorkError, WorkEvent, WorkPhase, WorkState, WorkStreamId,
    events::{PrivateWorkFailure, WorkCancelled},
};

/// Cancels offered or claimed work. A claimed cancel must match the live fence and caller.
#[derive(Debug, Clone)]
pub struct CancelWork {
    stream: WorkStreamId,
    expected_revision: NonZeroU64,
    fencing_token: Option<FencingToken>,
    caller: Option<CallerId>,
    now: UnixMillis,
    failure: Option<PrivateWorkFailure>,
}

impl CancelWork {
    pub fn offered(stream: WorkStreamId, expected_revision: NonZeroU64, now: UnixMillis) -> Self {
        Self {
            stream,
            expected_revision,
            fencing_token: None,
            caller: None,
            now,
            failure: None,
        }
    }

    pub fn claimed(
        stream: WorkStreamId,
        expected_revision: NonZeroU64,
        fencing_token: FencingToken,
        caller: CallerId,
        now: UnixMillis,
    ) -> Self {
        Self {
            stream,
            expected_revision,
            fencing_token: Some(fencing_token),
            caller: Some(caller),
            now,
            failure: None,
        }
    }

    /// Records why private pinned work is closing without a successful result.
    pub fn with_private_failure(mut self, failure: PrivateWorkFailure) -> Self {
        self.failure = Some(failure);
        self
    }

    pub fn caller(&self) -> Option<&CallerId> {
        self.caller.as_ref()
    }

    pub fn fencing_token(&self) -> Option<FencingToken> {
        self.fencing_token
    }
}

impl Decider for CancelWork {
    type StreamId = WorkStreamId;
    type State = WorkState;
    type Event = WorkEvent;
    type DecideError = WorkError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &WorkState, command: &Self) -> Result<Decision<Self>, WorkError> {
        match state.phase() {
            WorkPhase::Offered { .. } => {
                if command.fencing_token.is_some() || command.caller.is_some() {
                    return Err(WorkError::Conflict);
                }
            }
            WorkPhase::Claimed {
                fencing_token, caller, ..
            } => {
                if command.fencing_token.as_ref() != Some(fencing_token) {
                    return Err(WorkError::StaleFence);
                }
                if command.caller.as_ref() != Some(caller) {
                    return Err(WorkError::WrongCaller);
                }
            }
            WorkPhase::Missing => return Err(WorkError::MissingWork),
            WorkPhase::Completed { .. } | WorkPhase::Cancelled { .. } => {
                return Err(WorkError::AlreadyTerminal);
            }
        }
        if let Some(failure) = command.failure {
            state.require_private_failure(failure, Some(command.now))?;
        }
        let revision = state.next_revision(&command.stream, command.expected_revision)?;
        Ok(Decision::event(WorkEvent::Cancelled(WorkCancelled {
            scope: command.stream.scope().clone(),
            revision,
            fencing_token: command.fencing_token,
            caller: command.caller.clone(),
            failure: command.failure,
        })))
    }
}
