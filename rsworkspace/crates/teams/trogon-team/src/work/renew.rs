use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    CallerId, FencingToken, UnixMillis, WorkError, WorkEvent, WorkPhase, WorkState, WorkStreamId, events::WorkRenewed,
};

/// Extends a live claim held by the same caller and fencing token.
#[derive(Debug, Clone)]
pub struct RenewWork {
    stream: WorkStreamId,
    expected_revision: NonZeroU64,
    fencing_token: FencingToken,
    caller: CallerId,
    now: UnixMillis,
    expires_at: UnixMillis,
}

impl RenewWork {
    pub fn new(
        stream: WorkStreamId,
        expected_revision: NonZeroU64,
        fencing_token: FencingToken,
        caller: CallerId,
        now: UnixMillis,
        expires_at: UnixMillis,
    ) -> Self {
        Self {
            stream,
            expected_revision,
            fencing_token,
            caller,
            now,
            expires_at,
        }
    }

    pub fn caller(&self) -> &CallerId {
        &self.caller
    }

    pub fn fencing_token(&self) -> FencingToken {
        self.fencing_token
    }
}

impl Decider for RenewWork {
    type StreamId = WorkStreamId;
    type State = WorkState;
    type Event = WorkEvent;
    type DecideError = WorkError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &WorkState, command: &Self) -> Result<Decision<Self>, WorkError> {
        if command.expires_at <= command.now {
            return Err(WorkError::InvalidExpiry);
        }
        let WorkPhase::Claimed {
            fencing_token,
            caller,
            expires_at,
            ..
        } = state.phase()
        else {
            return match state.phase() {
                WorkPhase::Missing | WorkPhase::Offered { .. } => Err(WorkError::NotClaimed),
                WorkPhase::Completed { .. } | WorkPhase::Cancelled { .. } => Err(WorkError::AlreadyTerminal),
                WorkPhase::Claimed { .. } => unreachable!(),
            };
        };
        if *fencing_token != command.fencing_token {
            return Err(WorkError::StaleFence);
        }
        if caller != &command.caller {
            return Err(WorkError::WrongCaller);
        }
        if *expires_at <= command.now {
            return Err(WorkError::ClaimExpired);
        }
        if command.expires_at <= *expires_at {
            return Err(WorkError::InvalidExpiry);
        }
        let revision = state.next_revision(&command.stream, command.expected_revision)?;
        Ok(Decision::event(WorkEvent::Renewed(WorkRenewed {
            scope: command.stream.scope().clone(),
            revision,
            fencing_token: command.fencing_token,
            caller: command.caller.clone(),
            expires_at: command.expires_at,
        })))
    }
}
