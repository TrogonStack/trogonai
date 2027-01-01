use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_t3code_tasks_proto::v1alpha1;

use super::TaskRefusalError;
use super::domain::{TaskDefinition, TaskStreamId, Trigger};
use super::state::{TaskStateView, event};

/// Replaces the whole definition. Only a changed trigger replaces the timer.
#[derive(Debug, Clone)]
pub struct UpdateTask {
    pub stream: TaskStreamId,
    pub definition: TaskDefinition,
}

impl Decider for UpdateTask {
    type StreamId = TaskStreamId;
    type State = TaskStateView;
    type Event = v1alpha1::TaskEvent;
    type DecideError = TaskRefusalError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.require_present()?;
        let current = state
            .definition
            .as_option()
            .and_then(|d| Trigger::try_from(d.trigger.as_option()).ok());
        let timing_changed = current.as_ref() != Some(&command.definition.trigger);
        Ok(Decision::event(event(v1alpha1::TaskUpdated {
            task_id: command.stream.task_id().to_string(),
            definition: buffa::MessageField::some((&command.definition).into()),
            timer_revision: state.timer_revision() + u64::from(timing_changed),
            timing_changed,
        })))
    }
}
