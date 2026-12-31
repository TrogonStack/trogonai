//! Event and snapshot codecs for the task stream.

use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType, StateSnapshot,
};
use trogon_decider_codec::{
    EventIdentity, InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode,
    SnapshotType, SnapshotTypeName,
};

use super::{TaskEventCase, state_v1alpha1, v1alpha1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type};

/// Why a task event payload could not be encoded or decoded.
pub type TaskEventPayloadError = EventPayloadError<buffa::DecodeError>;

/// Why a task state snapshot payload could not be decoded.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct TaskStateSnapshotPayloadError(#[source] buffa::DecodeError);

macro_rules! variants {
    ($($variant:ident),+ $(,)?) => {
        impl EventEncode for v1alpha1::TaskEvent {
            type Error = TaskEventPayloadError;

            fn encode(&self) -> Result<Vec<u8>, Self::Error> {
                match self.event.as_ref().ok_or(TaskEventPayloadError::MissingEvent)? {
                    $(TaskEventCase::$variant(inner) => Ok(inner.encode_to_vec()),)+
                }
            }
        }

        impl EventDecode for v1alpha1::TaskEvent {
            type Error = TaskEventPayloadError;

            fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
                let mut decoded: Option<Result<TaskEventCase, buffa::DecodeError>> = None;
                $(
                    if decoded.is_none() {
                        decoded = decode_event_case::<v1alpha1::$variant, TaskEventCase>(&event);
                    }
                )+
                let Some(decoded) = decoded else {
                    return Ok(EventDecodeOutcome::Skipped);
                };
                let case = decoded.map_err(TaskEventPayloadError::Decode)?;
                Ok(EventDecodeOutcome::Decoded(v1alpha1::TaskEvent { event: Some(case) }))
            }
        }

        impl EventType for v1alpha1::TaskEvent {
            type Error = TaskEventPayloadError;

            fn event_type(&self) -> Result<&'static str, Self::Error> {
                match self.event.as_ref().ok_or(TaskEventPayloadError::MissingEvent)? {
                    $(TaskEventCase::$variant(_) => Ok(event_type::<v1alpha1::$variant>()),)+
                }
            }
        }

        impl EventIdentity for v1alpha1::TaskEvent {}
    };
}

variants!(
    TaskCreated,
    TaskUpdated,
    TaskEnabled,
    TaskDisabled,
    TaskRemoved,
    TaskThreadBound,
    TaskRunStarted,
    TaskRunFinished,
    TaskOccurrenceSkipped,
    TaskTimerStatusRecorded,
);

impl StateSnapshot for state_v1alpha1::TaskState {
    type Payload = Self;
}

impl AsRef<Self> for state_v1alpha1::TaskState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1alpha1::TaskState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1alpha1::TaskState {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1alpha1::TaskState {
    type Error = TaskStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(TaskStateSnapshotPayloadError)
    }
}

#[cfg(test)]
mod tests;
