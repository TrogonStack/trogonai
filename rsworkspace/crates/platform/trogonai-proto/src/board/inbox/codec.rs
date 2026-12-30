use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

use super::{InboxEventCase, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type};

pub type InboxEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::InboxEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", inbox_event_kind)
    }
}

pub const fn inbox_event_kind(event: &InboxEventCase) -> &'static str {
    match event {
        InboxEventCase::AttentionObserved(_) => "inbox.attention_observed",
        InboxEventCase::ScanAdvanced(_) => "inbox.scan_advanced",
        InboxEventCase::Read(_) => "inbox.read",
        InboxEventCase::Dismissed(_) => "inbox.dismissed",
        InboxEventCase::Snoozed(_) => "inbox.snoozed",
        InboxEventCase::ReminderScheduled(_) => "inbox.reminder_scheduled",
        InboxEventCase::ReminderSurfaced(_) => "inbox.reminder_surfaced",
        InboxEventCase::ReminderSuppressed(_) => "inbox.reminder_suppressed",
        InboxEventCase::ReviewRetracted(_) => "inbox.review_retracted",
    }
}

impl EventEncode for v1::InboxEvent {
    type Error = InboxEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_case)
            .ok_or(InboxEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::InboxEvent {
    type Error = InboxEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let decoded = decode_event_case::<v1::InboxAttentionObserved, InboxEventCase>(&event)
            .or_else(|| decode_event_case::<v1::InboxScanAdvanced, InboxEventCase>(&event))
            .or_else(|| decode_event_case::<v1::InboxRead, InboxEventCase>(&event))
            .or_else(|| decode_event_case::<v1::InboxDismissed, InboxEventCase>(&event))
            .or_else(|| decode_event_case::<v1::InboxSnoozed, InboxEventCase>(&event))
            .or_else(|| decode_event_case::<v1::InboxReminderScheduled, InboxEventCase>(&event))
            .or_else(|| decode_event_case::<v1::InboxReminderSurfaced, InboxEventCase>(&event))
            .or_else(|| decode_event_case::<v1::InboxReminderSuppressed, InboxEventCase>(&event))
            .or_else(|| decode_event_case::<v1::InboxReviewRetracted, InboxEventCase>(&event));
        match decoded {
            Some(Ok(event)) => Ok(EventDecodeOutcome::Decoded(v1::InboxEvent { event: Some(event) })),
            Some(Err(error)) => Err(InboxEventPayloadError::Decode(error)),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

impl EventType for v1::InboxEvent {
    type Error = InboxEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(case_type)
            .ok_or(InboxEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::InboxEvent {}

fn encode_case(event: &InboxEventCase) -> Vec<u8> {
    match event {
        InboxEventCase::AttentionObserved(inner) => inner.encode_to_vec(),
        InboxEventCase::ScanAdvanced(inner) => inner.encode_to_vec(),
        InboxEventCase::Read(inner) => inner.encode_to_vec(),
        InboxEventCase::Dismissed(inner) => inner.encode_to_vec(),
        InboxEventCase::Snoozed(inner) => inner.encode_to_vec(),
        InboxEventCase::ReminderScheduled(inner) => inner.encode_to_vec(),
        InboxEventCase::ReminderSurfaced(inner) => inner.encode_to_vec(),
        InboxEventCase::ReminderSuppressed(inner) => inner.encode_to_vec(),
        InboxEventCase::ReviewRetracted(inner) => inner.encode_to_vec(),
    }
}

fn case_type(event: &InboxEventCase) -> &'static str {
    match event {
        InboxEventCase::AttentionObserved(_) => event_type::<v1::InboxAttentionObserved>(),
        InboxEventCase::ScanAdvanced(_) => event_type::<v1::InboxScanAdvanced>(),
        InboxEventCase::Read(_) => event_type::<v1::InboxRead>(),
        InboxEventCase::Dismissed(_) => event_type::<v1::InboxDismissed>(),
        InboxEventCase::Snoozed(_) => event_type::<v1::InboxSnoozed>(),
        InboxEventCase::ReminderScheduled(_) => event_type::<v1::InboxReminderScheduled>(),
        InboxEventCase::ReminderSurfaced(_) => event_type::<v1::InboxReminderSurfaced>(),
        InboxEventCase::ReminderSuppressed(_) => event_type::<v1::InboxReminderSuppressed>(),
        InboxEventCase::ReviewRetracted(_) => event_type::<v1::InboxReviewRetracted>(),
    }
}
