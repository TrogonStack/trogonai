use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_board_coordination_proto::watchers::v1;

use super::{DeadLetterDecideError, proto::dead_lettered, state::DeadLetters, values::DeadLetter};

/// Dead-letters one delivery. `subject` is the watcher's dead letter stream.
#[derive(Clone, Debug)]
pub struct DeadLetterDelivery {
    pub subject: String,
    pub dead_letter: DeadLetter,
}

impl Decider for DeadLetterDelivery {
    type StreamId = str;
    type State = DeadLetters;
    type Event = v1::DeadLetterEvent;
    type DecideError = DeadLetterDecideError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.subject
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.contains(&command.dead_letter.delivery_id) {
            return Err(DeadLetterDecideError::AlreadyDeadLettered);
        }
        Ok(Decision::event(dead_lettered(&command.dead_letter)))
    }
}
