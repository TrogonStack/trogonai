use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_t3code_tasks_proto::v1alpha1;

use super::TaskRefusalError;
use super::domain::{TaskStreamId, ThreadId};
use super::state::{TaskStateView, event};

#[derive(Debug, Clone)]
pub struct BindTaskThread {
    pub stream: TaskStreamId,
    pub thread_id: ThreadId,
}

impl Decider for BindTaskThread {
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
        let bound = state.definition.as_option().and_then(|d| d.thread_id.as_deref());
        if bound == Some(command.thread_id.as_str()) {
            return Err(TaskRefusalError::ThreadAlreadyBound);
        }
        Ok(Decision::event(event(v1alpha1::TaskThreadBound {
            task_id: command.stream.task_id().to_string(),
            thread_id: command.thread_id.to_string(),
        })))
    }
}
