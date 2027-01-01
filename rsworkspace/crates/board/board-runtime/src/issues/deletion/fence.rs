//! Fence command for the thread and artifact subjects of a deleted issue.
//!
//! A fence moves the subject version, so a writer that resolved the subject
//! before the deletion fails its optimistic append. A retried step sees
//! [`IssueDeletionFenceTerminalReason::Fenced`] and never writes a second fence.

use std::convert::Infallible;

use trogon_decider::{
    Active, Decider, Decision, EventData, EventDecode, EventEncode, EventType, Evolve, Terminal, TerminalCheck,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IssueDeletionFenceTerminalReason {
    Fenced,
}

impl Evolve<DeletionFenced> for Fence {
    type Error = Infallible;

    fn evolve(self, _: &DeletionFenced) -> Result<Self, Self::Error> {
        Ok(Self { fenced: true })
    }
}

impl Terminal for Fence {
    type Reason = IssueDeletionFenceTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        state.fenced.then_some(IssueDeletionFenceTerminalReason::Fenced)
    }
}

impl Decider for FenceDeletedIssue {
    type StreamId = str;
    type State = Fence;
    type Event = DeletionFenced;
    type DecideError = Infallible;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(_: Active<Fence>, command: &Self) -> Result<Decision<Self>, Infallible> {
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

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        if event.event_type != FENCE_TYPE {
            return Ok(None);
        }
        Ok(Some(Self {
            payload: event.payload.to_vec(),
        }))
    }
}

impl EventIdentity for DeletionFenced {}
