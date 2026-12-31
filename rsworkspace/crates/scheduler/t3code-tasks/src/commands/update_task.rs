use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_proto::t3code_tasks::v1alpha1;

use super::TaskRefusalError;
use super::domain::{TaskDefinition, TaskKey};
use super::state::{TaskStateView, event};

/// Replaces the whole definition. Only a changed trigger replaces the timer.
#[derive(Debug, Clone)]
pub struct UpdateTask {
    pub key: TaskKey,
    pub definition: TaskDefinition,
}

impl Decider for UpdateTask {
    type StreamId = TaskKey;
    type State = TaskStateView;
    type Event = v1alpha1::TaskEvent;
    type DecideError = TaskRefusalError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.key
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let current = state.trigger().ok_or(TaskRefusalError::NotFound)?;
        let timing_changed = current != &command.definition.trigger;
        Ok(Decision::event(event(v1alpha1::TaskUpdated {
            task_id: command.key.task_id().to_string(),
            definition: buffa::MessageField::some((&command.definition).into()),
            timer_revision: state.timer_revision() + u64::from(timing_changed),
            timing_changed,
        })))
    }
}
