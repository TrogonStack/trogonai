use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

use super::v1::{self, __buffa::oneof::task_plan_event::Event};
use trogon_decider_codec::protobuf::{decode_event_case, event_type};

type PayloadError = EventPayloadError<buffa::DecodeError>;

impl EventIdentity for v1::TaskPlanEvent {}

impl EventType for v1::TaskPlanEvent {
    type Error = PayloadError;

    fn event_type(&self) -> Result<&'static str, PayloadError> {
        Ok(match self.event.as_ref().ok_or(PayloadError::MissingEvent)? {
            Event::Recorded(_) => event_type::<v1::TaskPlanRecorded>(),
        })
    }
}

impl EventEncode for v1::TaskPlanEvent {
    type Error = PayloadError;

    fn encode(&self) -> Result<Vec<u8>, PayloadError> {
        Ok(match self.event.as_ref().ok_or(PayloadError::MissingEvent)? {
            Event::Recorded(value) => value.encode_to_vec(),
        })
    }
}

impl EventDecode for v1::TaskPlanEvent {
    type Error = PayloadError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, PayloadError> {
        match decode_event_case::<v1::TaskPlanRecorded, Event>(&data)
            .transpose()
            .map_err(PayloadError::Decode)?
        {
            Some(event) => Ok(EventDecodeOutcome::Decoded(Self { event: Some(event) })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}
