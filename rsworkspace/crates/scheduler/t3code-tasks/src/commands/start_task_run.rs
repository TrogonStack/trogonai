use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_t3code_tasks_proto::TaskRunStartedSource;
use trogonai_t3code_tasks_proto::v1alpha1;

use super::TaskRefusalError;
use super::domain::{Instant, Occurrence, RunId, TaskStreamId};
use super::state::{TaskStateView, event};

/// What asked for the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunSource {
    Manual,
    Occurrence(Occurrence),
}

/// Claims the task's single run slot. Claiming an occurrence also consumes it,
/// which is what makes a redelivered timer message safe to act on.
#[derive(Debug, Clone)]
pub struct StartTaskRun {
    pub stream: TaskStreamId,
    pub run_id: RunId,
    pub source: RunSource,
    pub started_at: Instant,
}

impl Decider for StartTaskRun {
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
        let source = match &command.source {
            RunSource::Manual => TaskRunStartedSource::from(v1alpha1::ManualRun {}),
            RunSource::Occurrence(occurrence) => {
                state.require_unconsumed(&command.stream, occurrence)?;
                if !state.enabled() {
                    return Err(TaskRefusalError::Disabled);
                }
                TaskRunStartedSource::from(v1alpha1::Occurrence::from(occurrence))
            }
        };
        if state.active_run.is_set() {
            return Err(TaskRefusalError::RunAlreadyActive);
        }
        let last = state.last_run.as_option().map(|run| run.run_id.as_str());
        if last == Some(command.run_id.to_string().as_str()) {
            return Err(TaskRefusalError::RunIdAlreadyUsed);
        }
        Ok(Decision::event(event(v1alpha1::TaskRunStarted {
            task_id: command.stream.task_id().to_string(),
            run_id: command.run_id.to_string(),
            started_at: buffa::MessageField::some(command.started_at.to_proto()),
            source: Some(source),
        })))
    }
}
