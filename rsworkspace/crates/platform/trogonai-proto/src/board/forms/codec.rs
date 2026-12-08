use buffa::Message as _;
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{IssueFormEventCase, state_v1, v1};
use crate::codec::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct IssueFormStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type IssueFormEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::IssueFormEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", issue_form_event_kind)
    }
}

pub const fn issue_form_event_kind(event: &IssueFormEventCase) -> &'static str {
    match event {
        IssueFormEventCase::Saved(_) => "issue_form.saved",
        IssueFormEventCase::Deleted(_) => "issue_form.deleted",
        IssueFormEventCase::Imported(_) => "issue_form.imported",
    }
}

impl EventEncode for v1::IssueFormEvent {
    type Error = IssueFormEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_issue_form_event_case)
            .ok_or(IssueFormEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::IssueFormEvent {
    type Error = IssueFormEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(event) = decode_event_case::<v1::IssueFormSaved, IssueFormEventCase>(&event)
            .or_else(|| decode_event_case::<v1::IssueFormDeleted, IssueFormEventCase>(&event))
            .or_else(|| decode_event_case::<v1::IssueFormImported, IssueFormEventCase>(&event))
        else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::IssueFormEvent { event: Some(event) }))
            .map_err(IssueFormEventPayloadError::Decode)
    }
}

impl EventType for v1::IssueFormEvent {
    type Error = IssueFormEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(issue_form_event_case_type)
            .ok_or(IssueFormEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::IssueFormEvent {}

impl StateSnapshot for state_v1::IssueFormStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::IssueFormStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::IssueFormStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::IssueFormStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::IssueFormStateSnapshot {
    type Error = IssueFormStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(IssueFormStateSnapshotPayloadError)
    }
}

fn encode_issue_form_event_case(event: &IssueFormEventCase) -> Vec<u8> {
    match event {
        IssueFormEventCase::Saved(inner) => inner.encode_to_vec(),
        IssueFormEventCase::Deleted(inner) => inner.encode_to_vec(),
        IssueFormEventCase::Imported(inner) => inner.encode_to_vec(),
    }
}

fn issue_form_event_case_type(event: &IssueFormEventCase) -> &'static str {
    match event {
        IssueFormEventCase::Saved(_) => event_type::<v1::IssueFormSaved>(),
        IssueFormEventCase::Deleted(_) => event_type::<v1::IssueFormDeleted>(),
        IssueFormEventCase::Imported(_) => event_type::<v1::IssueFormImported>(),
    }
}

#[cfg(test)]
mod tests;
