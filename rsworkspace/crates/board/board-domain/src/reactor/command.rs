use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    ReactorDecideError,
    proto::{failed, issued, settled},
    state::ReactorState,
    v1,
    values::{Pending, Retry, StepCommand, StepOutcome},
};

/// Records the command a lane decided for a step, before the reactor runs it. `after` is the
/// step the lane stood on when the reactor observed this one.
#[derive(Clone, Debug)]
pub struct IssueCommand {
    pub stream: String,
    pub lane: String,
    pub after: Option<String>,
    pub pending: Pending,
}

impl Decider for IssueCommand {
    type StreamId = str;
    type State = ReactorState;
    type Event = v1::ReactorEvent;
    type DecideError = ReactorDecideError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let lane = state.lane(&command.lane);
        let step = &command.pending.step;
        if let Some(pending) = lane.pending {
            if pending.step == *step && pending.command.yields_to(command.pending.command) {
                return Ok(Decision::event(issued(&command.lane, None, &command.pending)));
            }
            return Err(ReactorDecideError::InFlight(pending));
        }
        if lane.after.as_ref() == Some(step) {
            return Err(ReactorDecideError::Settled(lane.outcome));
        }
        if !lane.is_new() && lane.after != command.after {
            return Err(ReactorDecideError::Stale);
        }
        Ok(Decision::event(issued(
            &command.lane,
            command.after.as_deref(),
            &command.pending,
        )))
    }
}

/// Records that a lane finished a step. A step that needed no command settles as
/// [`StepOutcome::Skipped`] straight from the observation `after`.
#[derive(Clone, Debug)]
pub struct SettleStep {
    pub stream: String,
    pub lane: String,
    pub after: Option<String>,
    pub step: String,
    pub outcome: StepOutcome,
}

impl Decider for SettleStep {
    type StreamId = str;
    type State = ReactorState;
    type Event = v1::ReactorEvent;
    type DecideError = ReactorDecideError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let lane = state.lane(&command.lane);
        match lane.pending {
            Some(pending) if pending.step == command.step => {}
            Some(pending) => return Err(ReactorDecideError::InFlight(pending)),
            None if lane.after.as_ref() == Some(&command.step) => {
                return Err(ReactorDecideError::Settled(lane.outcome));
            }
            None if command.outcome == StepOutcome::Skipped && (lane.is_new() || lane.after == command.after) => {}
            None => return Err(ReactorDecideError::Stale),
        }
        Ok(Decision::event(settled(&command.lane, &command.step, command.outcome)))
    }
}

/// Records that a delivery failed and when the lane retries it.
#[derive(Clone, Debug)]
pub struct FailStep {
    pub stream: String,
    pub lane: String,
    pub retry: Retry,
}

impl Decider for FailStep {
    type StreamId = str;
    type State = ReactorState;
    type Event = v1::ReactorEvent;
    type DecideError = ReactorDecideError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let lane = state.lane(&command.lane);
        match lane.pending {
            Some(pending) if pending.step == command.retry.step && pending.command == StepCommand::DeliverEvent => {
                Ok(Decision::event(failed(&command.lane, &command.retry)))
            }
            Some(pending) => Err(ReactorDecideError::InFlight(pending)),
            None if lane.after.as_ref() == Some(&command.retry.step) => Err(ReactorDecideError::Settled(lane.outcome)),
            None => Err(ReactorDecideError::Stale),
        }
    }
}
