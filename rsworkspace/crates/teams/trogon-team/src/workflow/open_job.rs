use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    JobPlan, WorkflowError, WorkflowEvent, WorkflowPhase, WorkflowState, WorkflowStreamId, state::open_events,
};

/// Admits a pipeline and review-panel plan. Retries with the same request are idempotent.
#[derive(Debug, Clone)]
pub struct OpenJob {
    stream: WorkflowStreamId,
    plan: JobPlan,
}

impl OpenJob {
    pub fn new(stream: WorkflowStreamId, plan: JobPlan) -> Self {
        Self { stream, plan }
    }

    pub fn plan(&self) -> &JobPlan {
        &self.plan
    }
}

impl Decider for OpenJob {
    type StreamId = WorkflowStreamId;
    type State = WorkflowState;
    type Event = WorkflowEvent;
    type DecideError = WorkflowError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &WorkflowState, command: &Self) -> Result<Decision<Self>, WorkflowError> {
        if !matches!(state.phase(), WorkflowPhase::Missing) {
            return Err(state.matching_open(&command.plan));
        }
        Ok(Decision::events(open_events(
            command.stream.scope().clone(),
            command.plan.clone(),
        )?))
    }
}
