use trogon_decider::{Active, Decider, Decision, WritePrecondition};

use super::{
    ReactorDecideError,
    proto::{failed, issued, settled},
    state::ReactorState,
    v1,
    values::{Pending, Retry, StepCommand, StepOutcome},
};

/// Records the command a lane decided for a step, before the reactor runs it. `after` is the
/// step the lane stood on when the reactor observed this one.
///
/// A command already pending for the lane is replaced only by a worker that names its attempt in
/// `replaces`: either to take the same command over once its lease lapsed at `now_ms`, or to
/// escalate it to the command it yields to.
#[derive(Clone, Debug)]
pub struct IssueCommand {
    pub stream: String,
    pub lane: String,
    pub after: Option<String>,
    pub pending: Pending,
    pub replaces: Option<String>,
    pub now_ms: u64,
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

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let lane = state.lane(&command.lane);
        let step = &command.pending.step;
        if let Some(pending) = lane.pending {
            if pending.step != *step || command.replaces.as_ref() != Some(&pending.attempt) {
                return Err(ReactorDecideError::InFlight(pending));
            }
            let escalates = pending.command.yields_to(command.pending.command);
            if !escalates && pending.command != command.pending.command {
                return Err(ReactorDecideError::InFlight(pending));
            }
            if !escalates && command.now_ms < pending.lease_until_ms {
                return Err(ReactorDecideError::InFlight(pending));
            }
            return Ok(Decision::event(issued(&command.lane, None, &command.pending)));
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

/// Records that a lane finished a step. Only the attempt that holds the pending command settles
/// it. A step that needed no command settles as [`StepOutcome::Skipped`] without an attempt,
/// straight from the observation `after`, and only while nothing is pending.
#[derive(Clone, Debug)]
pub struct SettleStep {
    pub stream: String,
    pub lane: String,
    pub after: Option<String>,
    pub step: String,
    pub outcome: StepOutcome,
    pub attempt: Option<String>,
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

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let lane = state.lane(&command.lane);
        match lane.pending {
            Some(pending) if pending.step == command.step && command.attempt.as_ref() == Some(&pending.attempt) => {}
            Some(pending) => return Err(ReactorDecideError::InFlight(pending)),
            None if lane.after.as_ref() == Some(&command.step) => {
                return Err(ReactorDecideError::Settled(lane.outcome));
            }
            None if command.attempt.is_none()
                && command.outcome == StepOutcome::Skipped
                && (lane.is_new() || lane.after == command.after) => {}
            None => return Err(ReactorDecideError::Stale),
        }
        Ok(Decision::event(settled(
            &command.lane,
            &command.step,
            command.outcome,
            command.attempt.as_deref(),
        )))
    }
}

/// Records that a delivery failed and when the lane retries it. Only the attempt that holds the
/// pending delivery fails it, so a late failure of a replaced attempt never clears a newer one.
#[derive(Clone, Debug)]
pub struct FailStep {
    pub stream: String,
    pub lane: String,
    pub retry: Retry,
    pub attempt: String,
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

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let lane = state.lane(&command.lane);
        match lane.pending {
            Some(pending)
                if pending.step == command.retry.step
                    && pending.command == StepCommand::DeliverEvent
                    && pending.attempt == command.attempt =>
            {
                Ok(Decision::event(failed(&command.lane, &command.retry, &command.attempt)))
            }
            Some(pending) => Err(ReactorDecideError::InFlight(pending)),
            None if lane.after.as_ref() == Some(&command.retry.step) => Err(ReactorDecideError::Settled(lane.outcome)),
            None => Err(ReactorDecideError::Stale),
        }
    }
}
