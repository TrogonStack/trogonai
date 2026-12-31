use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

use super::v1::{self, __buffa::oneof::task_reactor_event::Event};
use trogon_decider_codec::protobuf::{decode_event_case, event_type};

type PayloadError = EventPayloadError<buffa::DecodeError>;

impl EventIdentity for v1::TaskReactorEvent {}

impl EventType for v1::TaskReactorEvent {
    type Error = PayloadError;

    fn event_type(&self) -> Result<&'static str, PayloadError> {
        Ok(match self.event.as_ref().ok_or(PayloadError::MissingEvent)? {
            Event::Planned(_) => event_type::<v1::ReactionPlanned>(),
            Event::Imported(_) => event_type::<v1::ReactorCursorImported>(),
            Event::Checkpoint(_) => event_type::<v1::ReactionCheckpoint>(),
            Event::Settled(_) => event_type::<v1::ReactionSettled>(),
        })
    }
}

impl EventEncode for v1::TaskReactorEvent {
    type Error = PayloadError;

    fn encode(&self) -> Result<Vec<u8>, PayloadError> {
        Ok(match self.event.as_ref().ok_or(PayloadError::MissingEvent)? {
            Event::Planned(value) => value.encode_to_vec(),
            Event::Imported(value) => value.encode_to_vec(),
            Event::Checkpoint(value) => value.encode_to_vec(),
            Event::Settled(value) => value.encode_to_vec(),
        })
    }
}

impl EventDecode for v1::TaskReactorEvent {
    type Error = PayloadError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, PayloadError> {
        let event = decode_event_case::<v1::ReactionPlanned, Event>(&data)
            .or_else(|| decode_event_case::<v1::ReactionSettled, Event>(&data))
            .or_else(|| decode_event_case::<v1::ReactorCursorImported, Event>(&data))
            .or_else(|| decode_event_case::<v1::ReactionCheckpoint, Event>(&data));
        match event.transpose().map_err(PayloadError::Decode)? {
            Some(event) => Ok(EventDecodeOutcome::Decoded(Self { event: Some(event) })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}
