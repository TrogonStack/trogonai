use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

use super::{PullWatcherEventCase, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type};

pub type PullWatcherEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl EventEncode for v1::PullWatcherEvent {
    type Error = PullWatcherEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_case)
            .ok_or(PullWatcherEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::PullWatcherEvent {
    type Error = PullWatcherEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match decode_case(event)? {
            Some(event) => Ok(EventDecodeOutcome::Decoded(v1::PullWatcherEvent { event: Some(event) })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

impl EventType for v1::PullWatcherEvent {
    type Error = PullWatcherEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(case_type)
            .ok_or(PullWatcherEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::PullWatcherEvent {}

fn encode_case(event: &PullWatcherEventCase) -> Vec<u8> {
    match event {
        PullWatcherEventCase::Registered(inner) => inner.encode_to_vec(),
        PullWatcherEventCase::Scanned(inner) => inner.encode_to_vec(),
        PullWatcherEventCase::MatchesChanged(inner) => inner.encode_to_vec(),
        PullWatcherEventCase::WakeReserved(inner) => inner.encode_to_vec(),
        PullWatcherEventCase::InboxReceived(inner) => inner.encode_to_vec(),
        PullWatcherEventCase::InboxChanged(inner) => inner.encode_to_vec(),
    }
}

fn decode_case(event: EventData<'_>) -> Result<Option<PullWatcherEventCase>, PullWatcherEventPayloadError> {
    let Some(event) = decode_event_case::<v1::Registered, PullWatcherEventCase>(&event)
        .or_else(|| decode_event_case::<v1::Scanned, PullWatcherEventCase>(&event))
        .or_else(|| decode_event_case::<v1::MatchesChanged, PullWatcherEventCase>(&event))
        .or_else(|| decode_event_case::<v1::WakeReserved, PullWatcherEventCase>(&event))
        .or_else(|| decode_event_case::<v1::InboxReceived, PullWatcherEventCase>(&event))
        .or_else(|| decode_event_case::<v1::InboxChanged, PullWatcherEventCase>(&event))
    else {
        return Ok(None);
    };
    event.map(Some).map_err(PullWatcherEventPayloadError::Decode)
}

fn case_type(event: &PullWatcherEventCase) -> &'static str {
    match event {
        PullWatcherEventCase::Registered(_) => event_type::<v1::Registered>(),
        PullWatcherEventCase::Scanned(_) => event_type::<v1::Scanned>(),
        PullWatcherEventCase::MatchesChanged(_) => event_type::<v1::MatchesChanged>(),
        PullWatcherEventCase::WakeReserved(_) => event_type::<v1::WakeReserved>(),
        PullWatcherEventCase::InboxReceived(_) => event_type::<v1::InboxReceived>(),
        PullWatcherEventCase::InboxChanged(_) => event_type::<v1::InboxChanged>(),
    }
}
