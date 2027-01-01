use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_t3code_tasks_proto::v1alpha1;

use super::TaskRefusalError;
use super::domain::{TaskDefinition, TaskKey, TaskStreamId};
use super::state::{Lifecycle, TaskStateView, event};

/// A task created disabled never fires until it is enabled.
#[derive(Debug, Clone)]
pub struct CreateTask {
    pub stream: TaskStreamId,
    /// What `stream` was derived from.
    pub key: TaskKey,
    pub definition: TaskDefinition,
    pub enabled: bool,
}

impl Decider for CreateTask {
    type StreamId = TaskStreamId;
    type State = TaskStateView;
    type Event = v1alpha1::TaskEvent;
    type DecideError = TaskRefusalError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match state.lifecycle() {
            Lifecycle::LIFECYCLE_UNSPECIFIED => Ok(Decision::event(event(v1alpha1::TaskCreated {
                identity: buffa::MessageField::some(command.key.identity()),
                definition: buffa::MessageField::some((&command.definition).into()),
                enabled: command.enabled,
                timer_revision: 1,
            }))),
            Lifecycle::LIFECYCLE_PRESENT => Err(TaskRefusalError::AlreadyExists),
            Lifecycle::LIFECYCLE_REMOVED => Err(TaskRefusalError::Removed),
        }
    }
}
