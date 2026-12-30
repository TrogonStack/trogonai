//! Fence command for the thread and artifact subjects of a deleted issue.
//!
//! A fence moves the subject version, so a writer that resolved the subject
//! before the deletion fails its optimistic append. A retried step sees
//! [`IssueDeletionFenceOutcome::Fenced`] and never writes a second fence.

use std::convert::Infallible;

use trogon_decider::{
    Active, Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, Terminal,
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
pub(super) enum IssueDeletionFenceOutcome {
    Fenced,
}

impl Evolve<DeletionFenced> for Fence {
    type Error = Infallible;

    fn evolve(self, _: &DeletionFenced) -> Result<Self, Self::Error> {
        Ok(Self { fenced: true })
    }
}

impl Terminal for Fence {
    type Outcome = IssueDeletionFenceOutcome;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        self.fenced.then_some(&IssueDeletionFenceOutcome::Fenced)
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

    fn decide(_: Active<'_, Fence>, command: &Self) -> Result<Decision<Self>, Infallible> {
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
