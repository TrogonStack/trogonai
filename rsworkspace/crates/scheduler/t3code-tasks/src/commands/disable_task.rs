use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_proto::t3code_tasks::v1alpha1;

use super::TaskRefusal;
use super::domain::TaskKey;
use super::state::{TaskStateView, event};

/// Pauses the timer. An active run is left to finish.
#[derive(Debug, Clone)]
pub struct DisableTask {
    pub key: TaskKey,
}

impl Decider for DisableTask {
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
        if !state.enabled() {
            return Err(TaskRefusal::AlreadyDisabled);
        }
        Ok(Decision::event(event(v1alpha1::TaskDisabled {
            task_id: command.key.task_id().to_string(),
        })))
    }
}
