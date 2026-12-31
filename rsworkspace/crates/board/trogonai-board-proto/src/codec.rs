use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{BoardEventCase, state_v1, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BoardStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type BoardEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::BoardEvent {
    /// Stable public kind string used by feeds and API projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", board_event_kind)
    }
}

pub const fn board_event_kind(event: &BoardEventCase) -> &'static str {
    match event {
        BoardEventCase::Created(_) => "board.created",
        BoardEventCase::ChannelCreated(_) => "channel.created",
        BoardEventCase::Granted(_) | BoardEventCase::GrantBundleCreated(_) => "grant.created",
        BoardEventCase::GrantBundleUpdated(_) => "grant.updated",
        BoardEventCase::TransferPermitAcquired(_) => "issue.transfer_permit_acquired",
        BoardEventCase::TransferPermitReleased(_) => "issue.transfer_permit_released",
        BoardEventCase::AuthorizationChangePending(_) => "grant.authorization_change_pending",
        BoardEventCase::SourceTransferAdmissionRecorded(_) => "issue.source_transfer_admission_recorded",
        BoardEventCase::AuthorizationChangeCompleted(_) => "grant.authorization_change_completed",
        BoardEventCase::Revoked(_) => "grant.revoked",
        BoardEventCase::ConnectorSyncChanged(_) => "connector.sync_changed",
        BoardEventCase::ConnectorSourceChanged(_) => "connector.source_changed",
        BoardEventCase::WatcherRegistered(_) => "watcher.registered",
        BoardEventCase::WatcherRevoked(_) => "watcher.revoked",
    }
}

pub fn board_event_type_kind(event_type: &str) -> Option<&'static str> {
    match event_type {
        <v1::Created as buffa::MessageName>::FULL_NAME => Some("board.created"),
        <v1::ChannelCreated as buffa::MessageName>::FULL_NAME => Some("channel.created"),
        <v1::Granted as buffa::MessageName>::FULL_NAME | <v1::GrantBundleCreated as buffa::MessageName>::FULL_NAME => {
            Some("grant.created")
        }
        <v1::GrantBundleUpdated as buffa::MessageName>::FULL_NAME => Some("grant.updated"),
        <v1::Revoked as buffa::MessageName>::FULL_NAME => Some("grant.revoked"),
        <v1::ConnectorSyncChanged as buffa::MessageName>::FULL_NAME => Some("connector.sync_changed"),
        <v1::ConnectorSourceChanged as buffa::MessageName>::FULL_NAME => Some("connector.source_changed"),
        <v1::WatcherRegistered as buffa::MessageName>::FULL_NAME => Some("watcher.registered"),
        <v1::WatcherRevoked as buffa::MessageName>::FULL_NAME => Some("watcher.revoked"),
        _ => None,
    }
}

impl EventEncode for v1::BoardEvent {
    type Error = BoardEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_board_event_case)
            .ok_or(BoardEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::BoardEvent {
    type Error = BoardEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match decode_board_event_case(event)? {
            Some(event) => Ok(EventDecodeOutcome::Decoded(v1::BoardEvent { event: Some(event) })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

impl EventType for v1::BoardEvent {
    type Error = BoardEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(board_event_case_type)
            .ok_or(BoardEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::BoardEvent {}

impl StateSnapshot for state_v1::BoardStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::BoardStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::BoardStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::BoardStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::BoardStateSnapshot {
    type Error = BoardStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(BoardStateSnapshotPayloadError)
    }
}

fn encode_board_event_case(event: &BoardEventCase) -> Vec<u8> {
    match event {
        BoardEventCase::Created(inner) => inner.encode_to_vec(),
        BoardEventCase::ChannelCreated(inner) => inner.encode_to_vec(),
        BoardEventCase::Granted(inner) => inner.encode_to_vec(),
        BoardEventCase::GrantBundleCreated(inner) => inner.encode_to_vec(),
        BoardEventCase::GrantBundleUpdated(inner) => inner.encode_to_vec(),
        BoardEventCase::ConnectorSyncChanged(inner) => inner.encode_to_vec(),
        BoardEventCase::ConnectorSourceChanged(inner) => inner.encode_to_vec(),
        BoardEventCase::TransferPermitAcquired(inner) => inner.encode_to_vec(),
        BoardEventCase::TransferPermitReleased(inner) => inner.encode_to_vec(),
        BoardEventCase::AuthorizationChangePending(inner) => inner.encode_to_vec(),
        BoardEventCase::SourceTransferAdmissionRecorded(inner) => inner.encode_to_vec(),
        BoardEventCase::AuthorizationChangeCompleted(inner) => inner.encode_to_vec(),
        BoardEventCase::Revoked(inner) => inner.encode_to_vec(),
        BoardEventCase::WatcherRegistered(inner) => inner.encode_to_vec(),
        BoardEventCase::WatcherRevoked(inner) => inner.encode_to_vec(),
    }
}

fn decode_board_event_case(event: EventData<'_>) -> Result<Option<BoardEventCase>, BoardEventPayloadError> {
    let Some(event) = decode_event_case::<v1::Created, BoardEventCase>(&event)
        .or_else(|| decode_event_case::<v1::ChannelCreated, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::Granted, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::GrantBundleCreated, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::GrantBundleUpdated, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::ConnectorSyncChanged, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::ConnectorSourceChanged, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::TransferPermitAcquired, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::TransferPermitReleased, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::AuthorizationChangePending, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::SourceTransferAdmissionRecorded, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::AuthorizationChangeCompleted, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::Revoked, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::WatcherRegistered, BoardEventCase>(&event))
        .or_else(|| decode_event_case::<v1::WatcherRevoked, BoardEventCase>(&event))
    else {
        return Ok(None);
    };

    event.map(Some).map_err(BoardEventPayloadError::Decode)
}

fn board_event_case_type(event: &BoardEventCase) -> &'static str {
    match event {
        BoardEventCase::Created(_) => event_type::<v1::Created>(),
        BoardEventCase::ChannelCreated(_) => event_type::<v1::ChannelCreated>(),
        BoardEventCase::Granted(_) => event_type::<v1::Granted>(),
        BoardEventCase::GrantBundleCreated(_) => event_type::<v1::GrantBundleCreated>(),
        BoardEventCase::GrantBundleUpdated(_) => event_type::<v1::GrantBundleUpdated>(),
        BoardEventCase::ConnectorSyncChanged(_) => event_type::<v1::ConnectorSyncChanged>(),
        BoardEventCase::ConnectorSourceChanged(_) => event_type::<v1::ConnectorSourceChanged>(),
        BoardEventCase::TransferPermitAcquired(_) => event_type::<v1::TransferPermitAcquired>(),
        BoardEventCase::TransferPermitReleased(_) => event_type::<v1::TransferPermitReleased>(),
        BoardEventCase::AuthorizationChangePending(_) => event_type::<v1::AuthorizationChangePending>(),
        BoardEventCase::SourceTransferAdmissionRecorded(_) => event_type::<v1::SourceTransferAdmissionRecorded>(),
        BoardEventCase::AuthorizationChangeCompleted(_) => event_type::<v1::AuthorizationChangeCompleted>(),
        BoardEventCase::Revoked(_) => event_type::<v1::Revoked>(),
        BoardEventCase::WatcherRegistered(_) => event_type::<v1::WatcherRegistered>(),
        BoardEventCase::WatcherRevoked(_) => event_type::<v1::WatcherRevoked>(),
    }
}

#[cfg(test)]
mod tests;
