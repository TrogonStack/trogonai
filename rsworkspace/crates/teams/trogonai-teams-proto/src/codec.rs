use buffa::Message as _;
use trogon_decider_codec::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType};

use super::{Event, MemberAdded, MemberRemoved, TeamCreated, TeamEvent};
use trogon_decider_codec::protobuf::{decode_event_case, event_type};

pub type TeamEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl EventEncode for TeamEvent {
    type Error = TeamEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.event.as_ref().ok_or(TeamEventPayloadError::MissingEvent)? {
            Event::TeamCreated(event) => Ok(event.encode_to_vec()),
            Event::MemberAdded(event) => Ok(event.encode_to_vec()),
            Event::MemberRemoved(event) => Ok(event.encode_to_vec()),
        }
    }
}

impl EventType for TeamEvent {
    type Error = TeamEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.event.as_ref().ok_or(TeamEventPayloadError::MissingEvent)? {
            Event::TeamCreated(_) => Ok(event_type::<TeamCreated>()),
            Event::MemberAdded(_) => Ok(event_type::<MemberAdded>()),
            Event::MemberRemoved(_) => Ok(event_type::<MemberRemoved>()),
        }
    }
}

impl EventDecode for TeamEvent {
    type Error = TeamEventPayloadError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let case = decode_event_case::<TeamCreated, Event>(&data)
            .or_else(|| decode_event_case::<MemberAdded, Event>(&data))
            .or_else(|| decode_event_case::<MemberRemoved, Event>(&data));
        match case {
            Some(Ok(event)) => Ok(EventDecodeOutcome::Decoded(Self { event: Some(event) })),
            Some(Err(error)) => Err(TeamEventPayloadError::Decode(error)),
            None => Err(TeamEventPayloadError::unknown_event_type(data.event_type)),
        }
    }
}
