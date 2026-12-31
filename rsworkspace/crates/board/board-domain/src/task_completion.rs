//! Task completion that carries the outputs the completing worker produced.
//!
//! The thread aggregate decides the completion, and the outputs travel on the
//! completed event as an intent. Saving them on the artifact aggregate is a
//! separate, idempotent command keyed by the task and its lease epoch, issued
//! after this one commits.

use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_board_threads_proto::threads::v1::TaskOutputIntent;

use crate::task::TaskCommand;
use crate::thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState};

/// Completes a claimed task and records the outputs it delivers.
pub struct CompleteTaskWithOutputs {
    pub command: ThreadCommand,
    pub outputs: TaskOutputIntent,
}

impl Decider for CompleteTaskWithOutputs {
    type StreamId = str;
    type State = ThreadState;
    type Event = ThreadEvent;
    type DecideError = ThreadError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.command.thread_id
    }

    fn decide(state: Active<ThreadState>, command: &Self) -> Result<Decision<Self>, ThreadError> {
        if !matches!(
            command.command.action,
            ThreadAction::Task {
                command: TaskCommand::Complete { .. },
                ..
            }
        ) {
            return Err(ThreadError::Invalid("task completion command"));
        }
        let mut events = state.decide(&command.command)?;
        let [event] = events.as_mut_slice() else {
            return Err(ThreadError::Invalid("task completion event"));
        };
        event
            .completed_mut()
            .ok_or(ThreadError::Invalid("task completion event"))?
            .outputs = command.outputs.clone().into();
        Ok(Decision::event(event.clone()))
    }
}

#[cfg(test)]
mod tests;
