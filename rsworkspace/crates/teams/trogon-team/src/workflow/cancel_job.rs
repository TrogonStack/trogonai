use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{WorkflowError, WorkflowEvent, WorkflowPhase, WorkflowState, WorkflowStreamId, events::JobCancelled};

/// Cancels an open job. Further results and reviews are rejected.
#[derive(Debug, Clone)]
pub struct CancelJob {
    stream: WorkflowStreamId,
    expected_revision: NonZeroU64,
}

impl CancelJob {
    pub fn new(stream: WorkflowStreamId, expected_revision: NonZeroU64) -> Self {
        Self {
            stream,
            expected_revision,
        }
    }
}

impl Decider for CancelJob {
    type StreamId = WorkflowStreamId;
    type State = WorkflowState;
    type Event = WorkflowEvent;
    type DecideError = WorkflowError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &WorkflowState, command: &Self) -> Result<Decision<Self>, WorkflowError> {
        match state.phase() {
            WorkflowPhase::Open { .. } => {
                if state.snapshot().is_completed() {
                    return Err(WorkflowError::Completed);
                }
            }
            WorkflowPhase::Cancelled { .. } => return Err(WorkflowError::Idempotent),
            WorkflowPhase::Missing => return Err(WorkflowError::MissingJob),
        }
        let revision = state.next_revision(&command.stream, command.expected_revision)?;
        Ok(Decision::event(WorkflowEvent::Cancelled(JobCancelled {
            scope: command.stream.scope().clone(),
            revision,
        })))
    }
}
