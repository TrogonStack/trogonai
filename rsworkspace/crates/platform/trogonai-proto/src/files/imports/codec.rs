use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType, StateSnapshot,
};
use trogon_decider_codec::{
    EventIdentity, InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode,
    SnapshotType, SnapshotTypeName,
};

use super::{FileImportEventCase, state_v1alpha1, v1alpha1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type};

pub type FileImportEventPayloadError = EventPayloadError<buffa::DecodeError>;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct FileImportStateSnapshotPayloadError(#[source] buffa::DecodeError);

impl EventEncode for v1alpha1::FileImportEvent {
    type Error = FileImportEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_file_import_event_case)
            .ok_or(FileImportEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1alpha1::FileImportEvent {
    type Error = FileImportEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match decode_file_import_event_case(event)? {
            Some(event) => Ok(EventDecodeOutcome::Decoded(v1alpha1::FileImportEvent {
                event: Some(event),
            })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

impl EventType for v1alpha1::FileImportEvent {
    type Error = FileImportEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(file_import_event_case_type)
            .ok_or(FileImportEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1alpha1::FileImportEvent {}

fn encode_file_import_event_case(event: &FileImportEventCase) -> Vec<u8> {
    match event {
        FileImportEventCase::FileImportRequested(inner) => inner.encode_to_vec(),
        FileImportEventCase::FileImportShared(inner) => inner.encode_to_vec(),
        FileImportEventCase::FileImportConnectionChanged(inner) => inner.encode_to_vec(),
        FileImportEventCase::FileImportAttemptStarted(inner) => inner.encode_to_vec(),
        FileImportEventCase::FileStored(inner) => inner.encode_to_vec(),
        FileImportEventCase::FileFetchFailed(inner) => inner.encode_to_vec(),
        FileImportEventCase::FileImportRetried(inner) => inner.encode_to_vec(),
    }
}

fn decode_file_import_event_case(
    event: EventData<'_>,
) -> Result<Option<FileImportEventCase>, FileImportEventPayloadError> {
    let Some(event) = decode_event_case::<v1alpha1::FileImportRequested, FileImportEventCase>(&event)
        .or_else(|| decode_event_case::<v1alpha1::FileImportShared, FileImportEventCase>(&event))
        .or_else(|| decode_event_case::<v1alpha1::FileImportConnectionChanged, FileImportEventCase>(&event))
        .or_else(|| decode_event_case::<v1alpha1::FileImportAttemptStarted, FileImportEventCase>(&event))
        .or_else(|| decode_event_case::<v1alpha1::FileStored, FileImportEventCase>(&event))
        .or_else(|| decode_event_case::<v1alpha1::FileFetchFailed, FileImportEventCase>(&event))
        .or_else(|| decode_event_case::<v1alpha1::FileImportRetried, FileImportEventCase>(&event))
    else {
        return Ok(None);
    };

    event.map(Some).map_err(FileImportEventPayloadError::Decode)
}

fn file_import_event_case_type(event: &FileImportEventCase) -> &'static str {
    match event {
        FileImportEventCase::FileImportRequested(_) => event_type::<v1alpha1::FileImportRequested>(),
        FileImportEventCase::FileImportShared(_) => event_type::<v1alpha1::FileImportShared>(),
        FileImportEventCase::FileImportConnectionChanged(_) => event_type::<v1alpha1::FileImportConnectionChanged>(),
        FileImportEventCase::FileImportAttemptStarted(_) => event_type::<v1alpha1::FileImportAttemptStarted>(),
        FileImportEventCase::FileStored(_) => event_type::<v1alpha1::FileStored>(),
        FileImportEventCase::FileFetchFailed(_) => event_type::<v1alpha1::FileFetchFailed>(),
        FileImportEventCase::FileImportRetried(_) => event_type::<v1alpha1::FileImportRetried>(),
    }
}

impl StateSnapshot for state_v1alpha1::State {
    type Payload = Self;
}

impl AsRef<Self> for state_v1alpha1::State {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1alpha1::State {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1alpha1::State {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1alpha1::State {
    type Error = FileImportStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(FileImportStateSnapshotPayloadError)
    }
}

#[cfg(test)]
mod tests;
