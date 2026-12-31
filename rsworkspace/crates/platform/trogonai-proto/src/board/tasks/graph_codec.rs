use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

use super::v1::{self, __buffa::oneof::task_graph_event::Event};
use trogon_decider_codec::protobuf::{decode_event_case, event_type};

type PayloadError = EventPayloadError<buffa::DecodeError>;

impl EventIdentity for v1::TaskGraphEvent {}

impl EventType for v1::TaskGraphEvent {
    type Error = PayloadError;

    fn event_type(&self) -> Result<&'static str, PayloadError> {
        Ok(match self.event.as_ref().ok_or(PayloadError::MissingEvent)? {
            Event::Registered(_) => event_type::<v1::TaskRegistered>(),
            Event::Proposed(_) => event_type::<v1::TaskNeedsProposed>(),
            Event::Committed(_) => event_type::<v1::TaskNeedsCommitted>(),
            Event::Abandoned(_) => event_type::<v1::TaskNeedsAbandoned>(),
        })
    }
}

impl EventEncode for v1::TaskGraphEvent {
    type Error = PayloadError;

    fn encode(&self) -> Result<Vec<u8>, PayloadError> {
        Ok(match self.event.as_ref().ok_or(PayloadError::MissingEvent)? {
            Event::Registered(value) => value.encode_to_vec(),
            Event::Proposed(value) => value.encode_to_vec(),
            Event::Committed(value) => value.encode_to_vec(),
            Event::Abandoned(value) => value.encode_to_vec(),
        })
    }
}

impl EventDecode for v1::TaskGraphEvent {
    type Error = PayloadError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, PayloadError> {
        let event = decode_event_case::<v1::TaskRegistered, Event>(&data)
            .or_else(|| decode_event_case::<v1::TaskNeedsProposed, Event>(&data))
            .or_else(|| decode_event_case::<v1::TaskNeedsCommitted, Event>(&data))
            .or_else(|| decode_event_case::<v1::TaskNeedsAbandoned, Event>(&data));
        match event.transpose().map_err(PayloadError::Decode)? {
            Some(event) => Ok(EventDecodeOutcome::Decoded(Self { event: Some(event) })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}
