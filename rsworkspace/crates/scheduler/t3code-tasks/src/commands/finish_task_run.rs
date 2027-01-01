use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_t3code_tasks_proto::v1alpha1;

use super::TaskRefusalError;
use super::domain::{Instant, RunError, RunId, TaskStreamId};
use super::state::{TaskStateView, event};

#[derive(Debug, Clone)]
pub struct FinishTaskRun {
    pub stream: TaskStreamId,
    pub run_id: RunId,
    pub succeeded: bool,
    pub error: Option<RunError>,
    pub finished_at: Instant,
}

impl Decider for FinishTaskRun {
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
        let active = state.active_run.as_option().map(|run| run.run_id.as_str());
        if active != Some(command.run_id.to_string().as_str()) {
            return Err(TaskRefusalError::RunNotActive);
        }
        let outcome = if command.succeeded {
            v1alpha1::RunOutcome::RUN_OUTCOME_SUCCEEDED
        } else {
            v1alpha1::RunOutcome::RUN_OUTCOME_FAILED
        };
        Ok(Decision::event(event(v1alpha1::TaskRunFinished {
            task_id: command.stream.task_id().to_string(),
            run_id: command.run_id.to_string(),
            outcome: outcome.into(),
            finished_at: buffa::MessageField::some(command.finished_at.to_proto()),
            error: command.error.as_ref().map(|error| error.as_str().to_owned()),
        })))
    }
}
