use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_t3code_tasks_proto::v1alpha1;

use super::TaskRefusalError;
use super::domain::TaskStreamId;
use super::state::{TaskStateView, event};

/// Leaves a tombstone: the id is never reusable.
#[derive(Debug, Clone)]
pub struct RemoveTask {
    pub stream: TaskStreamId,
}

impl Decider for RemoveTask {
    type StreamId = TaskStreamId;
    type State = TaskStateView;
    type Event = v1alpha1::TaskEvent;
    type DecideError = TaskRefusalError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.require_present()?;
        Ok(Decision::event(event(v1alpha1::TaskRemoved {
            task_id: command.stream.task_id().to_string(),
        })))
    }
}
