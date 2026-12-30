use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_proto::t3code_tasks::v1alpha1;

use super::TaskRefusal;
use super::domain::TaskKey;
use super::state::{TaskStateView, event};

/// Resumes the timer.
#[derive(Debug, Clone)]
pub struct EnableTask {
    pub key: TaskKey,
}

impl Decider for EnableTask {
    type StreamId = TaskKey;
    type State = TaskStateView;
    type Event = v1alpha1::TaskEvent;
    type DecideError = TaskRefusal;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.key
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.require_present()?;
        if state.enabled() {
            return Err(TaskRefusal::AlreadyEnabled);
        }
        Ok(Decision::event(event(v1alpha1::TaskEnabled {
            task_id: command.key.task_id().to_string(),
        })))
    }
}
