use buffa::Message;
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{IssueBookEventCase, constants::ISSUE_BOOK_SNAPSHOT_TYPE, state_v1, v1};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct IssueBookStateSnapshotPayloadError(#[source] buffa::DecodeError);

#[derive(Debug, thiserror::Error)]
pub enum IssueBookDecodeError {
    #[error(transparent)]
    Protobuf(#[from] buffa::DecodeError),
    #[error(transparent)]
    LegacyJson(#[from] serde_json::Error),
    #[error("legacy atomic transfers require a deployed JSON record")]
    InvalidTransferProvenance,
    #[error("stored issue event type and payload differ")]
    MismatchedEventType,
}

pub type IssueBookEventPayloadError = EventPayloadError<IssueBookDecodeError>;

pub type TransferContentPayloadError = EventPayloadError<buffa::DecodeError>;

macro_rules! impl_transfer_content_codec {
    ($record:ty, $event_type:literal) => {
        impl EventEncode for $record {
            type Error = TransferContentPayloadError;

            fn encode(&self) -> Result<Vec<u8>, Self::Error> {
                Ok(self.encode_to_vec())
            }
        }

        impl EventDecode for $record {
            type Error = TransferContentPayloadError;

            fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
                if event.event_type != $event_type {
                    return Ok(EventDecodeOutcome::Skipped);
                }
                Self::decode_from_slice(event.payload)
                    .map(EventDecodeOutcome::Decoded)
                    .map_err(TransferContentPayloadError::Decode)
            }
        }

        impl EventType for $record {
            type Error = TransferContentPayloadError;

            fn event_type(&self) -> Result<&'static str, Self::Error> {
                Ok($event_type)
            }
        }

        impl EventIdentity for $record {}
    };
}

impl_transfer_content_codec!(v1::TransferProcessEvent, "issue.transfer_process");
impl_transfer_content_codec!(v1::TransferContentState, "issue.transfer_content");
impl_transfer_content_codec!(v1::TransferContentFence, "issue.transfer_fence");
impl_transfer_content_codec!(v1::TransferContentUploads, "issue.attachment_content");

pub const fn ledger_event_type(event: &IssueBookEventCase) -> &'static str {
    match event {
        IssueBookEventCase::RootAttemptStarted(_) => "issue.root_attempt_started",
        IssueBookEventCase::RootAttemptCancelled(_) => "issue.root_attempt_cancelled",
        IssueBookEventCase::RootAttemptFinished(_) => "issue.root_attempt_finished",
        IssueBookEventCase::Created(_) => "issue.created",
        IssueBookEventCase::Updated(_) => "issue.updated",
        IssueBookEventCase::Closed(_) => "issue.closed",
        IssueBookEventCase::Reopened(_) => "issue.reopened",
        IssueBookEventCase::StatusChanged(_) => "issue.status_changed",
        IssueBookEventCase::Deleted(_) => "issue.deleted",
        IssueBookEventCase::SuggestionChanged(_) => "issue.suggestion_changed",
        IssueBookEventCase::SuggestionTransferred(_) => "issue.suggestion_transferred",
        IssueBookEventCase::TransferredOut(_) => "issue.transferred_out",
        IssueBookEventCase::TransferredIn(_) => "issue.transferred_in",
        IssueBookEventCase::MetadataChanged(_) => "issue.metadata_changed",
        IssueBookEventCase::TransferLocked(_) => "issue.transfer_locked",
        IssueBookEventCase::TransferRejected(_) => "issue.transfer_rejected",
        IssueBookEventCase::TransferUnlocked(_) => "issue.transfer_unlocked",
    }
}

pub const fn ledger_event_kind(event: &IssueBookEventCase) -> &'static str {
    ledger_event_type(event)
}

impl v1::IssueBookEvent {
    /// Stable public kind string used by feeds and API projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", ledger_event_kind)
    }
}

impl EventEncode for v1::IssueBookEvent {
    type Error = IssueBookEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_ledger_event_case)
            .ok_or(IssueBookEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::IssueBookEvent {
    type Error = IssueBookEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if event.payload.first() == Some(&b'{')
            && let Some(legacy) = super::legacy_json::decode(event.event_type, event.payload)
                .map_err(|error| IssueBookEventPayloadError::Decode(error.into()))?
        {
            if legacy.event_type()? != event.event_type {
                return Err(IssueBookEventPayloadError::Decode(
                    IssueBookDecodeError::MismatchedEventType,
                ));
            }
            return Ok(EventDecodeOutcome::Decoded(legacy));
        }
        let event = match event.event_type {
            "issue.root_attempt_started" => {
                decode_case::<v1::IssueRootAttemptStarted>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.root_attempt_cancelled" => {
                decode_case::<v1::IssueRootAttemptCancelled>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.root_attempt_finished" => {
                decode_case::<v1::IssueRootAttemptFinished>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.created" => decode_case::<v1::IssueCreated>(event.payload).map(IssueBookEventCase::from),
            "issue.updated" => decode_case::<v1::IssueUpdated>(event.payload).map(IssueBookEventCase::from),
            "issue.closed" => decode_case::<v1::IssueClosed>(event.payload).map(IssueBookEventCase::from),
            "issue.reopened" => decode_case::<v1::IssueReopened>(event.payload).map(IssueBookEventCase::from),
            "issue.status_changed" => {
                decode_case::<v1::IssueStatusChanged>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.deleted" => decode_case::<v1::IssueDeleted>(event.payload).map(IssueBookEventCase::from),
            "issue.suggestion_changed" => {
                decode_case::<v1::SuggestionChanged>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.suggestion_transferred" => {
                decode_case::<v1::SuggestionTransferred>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.transferred_out" => {
                decode_case::<v1::IssueTransferredOut>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.transferred_in" => {
                decode_case::<v1::IssueTransferredIn>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.metadata_changed" => {
                decode_case::<v1::IssueMetadataChanged>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.transfer_locked" => {
                decode_case::<v1::IssueTransferLocked>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.transfer_rejected" => {
                decode_case::<v1::IssueTransferRejected>(event.payload).map(IssueBookEventCase::from)
            }
            "issue.transfer_unlocked" => {
                decode_case::<v1::IssueTransferUnlocked>(event.payload).map(IssueBookEventCase::from)
            }
            _ => return Ok(EventDecodeOutcome::Skipped),
        };
        match event {
            Ok(IssueBookEventCase::TransferredOut(event)) if event.legacy_atomic => Err(
                IssueBookEventPayloadError::Decode(IssueBookDecodeError::InvalidTransferProvenance),
            ),
            Ok(IssueBookEventCase::TransferredIn(event)) if event.legacy_atomic => Err(
                IssueBookEventPayloadError::Decode(IssueBookDecodeError::InvalidTransferProvenance),
            ),
            Ok(event) => Ok(EventDecodeOutcome::Decoded(v1::IssueBookEvent { event: Some(event) })),
            Err(error) => Err(IssueBookEventPayloadError::Decode(error.into())),
        }
    }
}

impl EventType for v1::IssueBookEvent {
    type Error = IssueBookEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(ledger_event_type)
            .ok_or(IssueBookEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::IssueBookEvent {}

impl StateSnapshot for state_v1::IssueBookState {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::IssueBookState {
    fn as_ref(&self) -> &Self {
        self
    }
}

macro_rules! impl_issue_snapshot_codec {
    ($payload:ty, $name:expr) => {
        impl SnapshotType for $payload {
            type Error = InvalidSnapshotTypeNameError;

            fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
                SnapshotTypeName::new($name)
            }
        }

        impl SnapshotPayloadEncode for $payload {
            type Error = std::convert::Infallible;

            fn encode(&self) -> Result<Vec<u8>, Self::Error> {
                Ok(self.encode_to_vec())
            }
        }

        impl SnapshotPayloadDecode for $payload {
            type Error = IssueBookStateSnapshotPayloadError;

            fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
                Self::decode_from_slice(payload.payload).map_err(IssueBookStateSnapshotPayloadError)
            }
        }
    };
}

impl_issue_snapshot_codec!(state_v1::IssueBookState, ISSUE_BOOK_SNAPSHOT_TYPE);
impl_issue_snapshot_codec!(
    state_v1::DuplicateLinksSnapshot,
    <Self as buffa::MessageName>::FULL_NAME
);
impl_issue_snapshot_codec!(
    state_v1::IncomingTransfersSnapshot,
    <Self as buffa::MessageName>::FULL_NAME
);

fn decode_case<Payload>(payload: &[u8]) -> Result<Payload, buffa::DecodeError>
where
    Payload: Message + Default,
{
    Payload::decode_from_slice(payload)
}

fn encode_ledger_event_case(event: &IssueBookEventCase) -> Vec<u8> {
    match event {
        IssueBookEventCase::RootAttemptStarted(inner) => inner.encode_to_vec(),
        IssueBookEventCase::RootAttemptCancelled(inner) => inner.encode_to_vec(),
        IssueBookEventCase::RootAttemptFinished(inner) => inner.encode_to_vec(),
        IssueBookEventCase::Created(inner) => inner.encode_to_vec(),
        IssueBookEventCase::Updated(inner) => inner.encode_to_vec(),
        IssueBookEventCase::Closed(inner) => inner.encode_to_vec(),
        IssueBookEventCase::Reopened(inner) => inner.encode_to_vec(),
        IssueBookEventCase::StatusChanged(inner) => inner.encode_to_vec(),
        IssueBookEventCase::Deleted(inner) => inner.encode_to_vec(),
        IssueBookEventCase::SuggestionChanged(inner) => inner.encode_to_vec(),
        IssueBookEventCase::SuggestionTransferred(inner) => inner.encode_to_vec(),
        IssueBookEventCase::TransferredOut(inner) => inner.encode_to_vec(),
        IssueBookEventCase::TransferredIn(inner) => inner.encode_to_vec(),
        IssueBookEventCase::MetadataChanged(inner) => inner.encode_to_vec(),
        IssueBookEventCase::TransferLocked(inner) => inner.encode_to_vec(),
        IssueBookEventCase::TransferRejected(inner) => inner.encode_to_vec(),
        IssueBookEventCase::TransferUnlocked(inner) => inner.encode_to_vec(),
    }
}

#[cfg(test)]
mod tests;
