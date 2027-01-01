use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

use super::v1::{self, __buffa::oneof::task_claim_event::Event};
use trogon_decider_codec::protobuf::{decode_event_case, event_type};

type PayloadError = EventPayloadError<buffa::DecodeError>;

impl EventIdentity for v1::TaskClaimEvent {}

impl EventType for v1::TaskClaimEvent {
    type Error = PayloadError;

    fn event_type(&self) -> Result<&'static str, PayloadError> {
        Ok(match self.event.as_ref().ok_or(PayloadError::MissingEvent)? {
            Event::Opened(_) => event_type::<v1::ClaimOpened>(),
            Event::Pinned(_) => event_type::<v1::ClaimPinned>(),
            Event::Missed(_) => event_type::<v1::ClaimMissed>(),
            Event::Won(_) => event_type::<v1::ClaimWon>(),
        })
    }
}

impl EventEncode for v1::TaskClaimEvent {
    type Error = PayloadError;

    fn encode(&self) -> Result<Vec<u8>, PayloadError> {
        Ok(match self.event.as_ref().ok_or(PayloadError::MissingEvent)? {
            Event::Opened(value) => value.encode_to_vec(),
            Event::Pinned(value) => value.encode_to_vec(),
            Event::Missed(value) => value.encode_to_vec(),
            Event::Won(value) => value.encode_to_vec(),
        })
    }
}

impl EventDecode for v1::TaskClaimEvent {
    type Error = PayloadError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, PayloadError> {
        let event = decode_event_case::<v1::ClaimOpened, Event>(&data)
            .or_else(|| decode_event_case::<v1::ClaimPinned, Event>(&data))
            .or_else(|| decode_event_case::<v1::ClaimMissed, Event>(&data))
            .or_else(|| decode_event_case::<v1::ClaimWon, Event>(&data));
        match event.transpose().map_err(PayloadError::Decode)? {
            Some(event) => Ok(EventDecodeOutcome::Decoded(Self { event: Some(event) })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}
