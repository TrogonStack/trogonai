use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_t3code_tasks_proto::v1alpha1;

use super::TaskRefusalError;
use super::domain::{Occurrence, TaskStreamId};
use super::state::{TaskStateView, event};

/// Records a missed run, so its redelivery is refused.
#[derive(Debug, Clone)]
pub struct SkipTaskOccurrence {
    pub stream: TaskStreamId,
    pub occurrence: Occurrence,
}

impl Decider for SkipTaskOccurrence {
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
        state.require_unconsumed(&command.stream, &command.occurrence)?;
        Ok(Decision::event(event(v1alpha1::TaskOccurrenceSkipped {
            task_id: command.stream.task_id().to_string(),
            occurrence: buffa::MessageField::some((&command.occurrence).into()),
        })))
    }
}
