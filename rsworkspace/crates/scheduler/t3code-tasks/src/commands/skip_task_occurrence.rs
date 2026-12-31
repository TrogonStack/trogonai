use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_proto::t3code_tasks::v1alpha1;

use super::TaskRefusalError;
use super::domain::{Occurrence, TaskKey};
use super::state::{TaskStateView, event};

/// Records a missed run, so its redelivery is refused.
#[derive(Debug, Clone)]
pub struct SkipTaskOccurrence {
    pub key: TaskKey,
    pub occurrence: Occurrence,
}

impl Decider for SkipTaskOccurrence {
    type StreamId = TaskKey;
    type State = TaskStateView;
    type Event = v1alpha1::TaskEvent;
    type DecideError = TaskRefusalError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.key
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.require_present()?;
        state.require_unconsumed(&command.key, &command.occurrence)?;
        Ok(Decision::event(event(v1alpha1::TaskOccurrenceSkipped {
            task_id: command.key.task_id().to_string(),
            occurrence: buffa::MessageField::some((&command.occurrence).into()),
        })))
    }
}
