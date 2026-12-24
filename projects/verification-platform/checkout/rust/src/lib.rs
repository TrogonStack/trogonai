//! One retained order stream per payment attempt.

use std::convert::Infallible;

use serde::{Deserialize, Serialize};
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve,
    WritePrecondition,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    #[default]
    New,
    Pending,
    Uncertain,
    Authorized,
    Declined,
    Captured,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Request,
    Authorize,
    Decline,
    Timeout,
    Capture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Requested,
    Authorized,
    Declined,
    TimedOut,
    Captured,
}

#[derive(Debug, Clone)]
pub struct Payment {
    pub order: String,
    pub command: Command,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("command refused in the current payment state")]
pub struct Refused;

#[derive(Debug, thiserror::Error)]
#[error("invalid payment history")]
pub struct InvalidHistory;

impl Decider for Payment {
    type StreamId = str;
    type State = State;
    type Event = Event;
    type DecideError = Refused;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.order
    }

    fn decide(state: &State, command: &Self) -> Result<Decision<Self>, Refused> {
        match (*state, command.command) {
            (State::New, Command::Request) => Ok(Decision::event(Event::Requested)),
            (State::Pending, Command::Authorize) => Ok(Decision::event(Event::Authorized)),
            (State::Pending, Command::Decline) => Ok(Decision::event(Event::Declined)),
            (State::Pending, Command::Timeout) => Ok(Decision::event(Event::TimedOut)),
            (State::Uncertain, Command::Authorize) => Ok(Decision::event(Event::Authorized)),
            (State::Uncertain, Command::Decline) => Ok(Decision::event(Event::Declined)),
            (State::Authorized, Command::Capture) => Ok(Decision::event(Event::Captured)),
            _ => Err(Refused),
        }
    }
}

impl Evolve<Event> for State {
    type Error = InvalidHistory;

    fn evolve(self, event: &Event) -> Result<Self, InvalidHistory> {
        match (self, *event) {
            (State::New, Event::Requested) => Ok(State::Pending),
            (State::Pending, Event::Authorized) => Ok(State::Authorized),
            (State::Pending, Event::Declined) => Ok(State::Declined),
            (State::Pending, Event::TimedOut) => Ok(State::Uncertain),
            (State::Uncertain, Event::Authorized) => Ok(State::Authorized),
            (State::Uncertain, Event::Declined) => Ok(State::Declined),
            (State::Authorized, Event::Captured) => Ok(State::Captured),
            _ => Err(InvalidHistory),
        }
    }
}

#[cfg(feature = "transport")]
impl trogon_decider_runtime::EventIdentity for Event {}

const EVENT_TYPE: &str = "checkout.payment.v1";

impl EventType for Event {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Infallible> {
        Ok(EVENT_TYPE)
    }
}

impl EventEncode for Event {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Infallible> {
        let tag = match self {
            Event::Requested => 1,
            Event::Authorized => 2,
            Event::Declined => 3,
            Event::TimedOut => 4,
            Event::Captured => 5,
        };
        Ok(vec![tag])
    }
}

#[derive(Debug, thiserror::Error)]
#[error("unsupported checkout payment envelope")]
pub struct InvalidEnvelope;

impl EventDecode for Event {
    type Error = InvalidEnvelope;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, InvalidEnvelope> {
        if data.event_type != EVENT_TYPE {
            return Err(InvalidEnvelope);
        }
        let event = match data.payload {
            [1] => Event::Requested,
            [2] => Event::Authorized,
            [3] => Event::Declined,
            [4] => Event::TimedOut,
            [5] => Event::Captured,
            _ => return Err(InvalidEnvelope),
        };
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

#[cfg(feature = "provider")]
pub mod provider;
