//! Task completion that carries the outputs the completing worker produced.
//!
//! The thread aggregate decides the completion, and the outputs travel on the
//! completed event as an intent. Saving them on the artifact aggregate is a
//! separate, idempotent command keyed by the task and its lease epoch, issued
//! after this one commits.

use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_board_threads_proto::threads::v1::TaskOutputIntent;

use crate::task::TaskCommand;
use crate::thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState, ThreadWrite};

/// Completes a claimed task and records the outputs it delivers.
pub struct CompleteTaskWithOutputs<'a> {
    write: ThreadWrite<'a>,
    outputs: TaskOutputIntent,
}

impl<'a> CompleteTaskWithOutputs<'a> {
    pub fn new(command: &'a ThreadCommand, outputs: TaskOutputIntent) -> Result<Self, ThreadError> {
        if !matches!(
            command.action,
            ThreadAction::Task {
                command: TaskCommand::Complete { .. },
                ..
            }
        ) {
            return Err(ThreadError::Invalid("task completion command"));
        }
        Ok(Self {
            write: ThreadWrite::new(command, true)?,
            outputs,
        })
    }

    pub fn thread_command(&self) -> &ThreadCommand {
        self.write.command()
    }
}

impl Decider for CompleteTaskWithOutputs<'_> {
    type StreamId = str;
    type State = ThreadState;
    type Event = ThreadEvent;
    type DecideError = ThreadError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        self.write.stream_id()
    }

    fn decide(state: Active<ThreadState>, command: &Self) -> Result<Decision<Self>, ThreadError> {
        let [mut event]: [ThreadEvent; 1] = state
            .decide(&command.write)?
            .try_into()
            .map_err(|_| ThreadError::Invalid("task completion event"))?;
        event
            .completed_mut()
            .ok_or(ThreadError::Invalid("task completion event"))?
            .outputs = command.outputs.clone().into();
        Ok(Decision::event(event))
    }
}

#[cfg(test)]
mod tests;
