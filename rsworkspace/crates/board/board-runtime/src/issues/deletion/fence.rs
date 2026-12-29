//! Fence command for the thread and artifact subjects of a deleted issue.
//!
//! A fence moves the subject version, so a writer that resolved the subject
//! before the deletion fails its optimistic append. Fencing an already fenced
//! subject is rejected with [`FenceError::AlreadyFenced`], which the process
//! manager treats as success, so a retried step never writes a second fence.

use std::convert::Infallible;

use trogon_decider::{
    Decider, DeciderState, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve,
    WritePrecondition,
};
use trogon_decider_runtime::EventIdentity;

use super::constants::FENCE_TYPE;

/// Fences one subject of a deleted issue with the given payload.
pub(super) struct FenceDeletedIssue {
    pub(super) stream_id: String,
    pub(super) payload: Vec<u8>,
}

#[derive(Clone, Debug)]
pub(super) struct DeletionFenced {
    payload: Vec<u8>,
}

/// Whether the subject already carries a deletion fence.
#[derive(Default)]
pub(super) struct Fence {
    fenced: bool,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum FenceError {
    #[error("issue subject already fenced")]
    AlreadyFenced,
}

impl Evolve<DeletionFenced> for Fence {
    type Error = Infallible;

    fn evolve(self, _: &DeletionFenced) -> Result<Self, Self::Error> {
        Ok(Self { fenced: true })
    }
}

impl DeciderState<DeletionFenced> for Fence {
    fn is_terminal(&self) -> bool {
        self.fenced
    }
}

impl Decider for FenceDeletedIssue {
    type StreamId = str;
    type State = Fence;
    type Event = DeletionFenced;
    type DecideError = FenceError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: &Fence, command: &Self) -> Result<Decision<Self>, FenceError> {
        if state.fenced {
            return Err(FenceError::AlreadyFenced);
        }
        Ok(Decision::event(DeletionFenced {
            payload: command.payload.clone(),
        }))
    }
}

impl EventType for DeletionFenced {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(FENCE_TYPE)
    }
}

impl EventEncode for DeletionFenced {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.payload.clone())
    }
}

impl EventDecode for DeletionFenced {
    type Error = Infallible;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if event.event_type != FENCE_TYPE {
            return Ok(EventDecodeOutcome::Skipped);
        }
        Ok(EventDecodeOutcome::Decoded(Self {
            payload: event.payload.to_vec(),
        }))
    }
}

impl EventIdentity for DeletionFenced {}
