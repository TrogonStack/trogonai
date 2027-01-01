use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_t3code_tasks_proto::TimerStatusKind;
use trogonai_t3code_tasks_proto::v1alpha1;

use super::TaskRefusalError;
use super::domain::TaskStreamId;
use super::state::{TaskStateView, event};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerOutcome {
    Armed,
    /// The scheduler's reason code.
    Rejected(String),
}

/// Issued only by the timer processor. It has no wire form, so the public host
/// cannot be asked to run it.
#[derive(Debug, Clone)]
pub struct RecordTimerStatus {
    pub stream: TaskStreamId,
    pub timer_revision: u64,
    pub outcome: TimerOutcome,
}

impl Decider for RecordTimerStatus {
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
        let status = v1alpha1::TimerStatus {
            kind: Some(match &command.outcome {
                TimerOutcome::Armed => TimerStatusKind::from(v1alpha1::timer_status::Armed {}),
                TimerOutcome::Rejected(reason) => {
                    TimerStatusKind::from(v1alpha1::timer_status::Rejected { reason: reason.clone() })
                }
            }),
        };
        if command.timer_revision != state.timer_revision() || state.timer_status.as_option() == Some(&status) {
            return Err(TaskRefusalError::Unchanged);
        }
        Ok(Decision::event(event(v1alpha1::TaskTimerStatusRecorded {
            task_id: command.stream.task_id().to_string(),
            timer_revision: command.timer_revision,
            status: buffa::MessageField::some(status),
        })))
    }
}
