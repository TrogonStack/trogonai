use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{ReservationEventCase, state_v1, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ReservationStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type ReservationEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::ReservationEvent {
    /// Stable public kind string for the event.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", reservation_event_kind)
    }
}

pub const fn reservation_event_kind(event: &ReservationEventCase) -> &'static str {
    match event {
        ReservationEventCase::Reserved(_) => "reservation.reserved",
        ReservationEventCase::TransferClaimAcquired(_) => "reservation.transfer_claim_acquired",
        ReservationEventCase::TransferClaimSettled(_) => "reservation.transfer_claim_settled",
        ReservationEventCase::Released(_) => "reservation.released",
        ReservationEventCase::Shared(_) => "reservation.shared",
    }
}

impl EventEncode for v1::ReservationEvent {
    type Error = ReservationEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_reservation_event_case)
            .ok_or(ReservationEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::ReservationEvent {
    type Error = ReservationEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match decode_reservation_event_case(event)? {
            Some(event) => Ok(EventDecodeOutcome::Decoded(v1::ReservationEvent { event: Some(event) })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

impl EventType for v1::ReservationEvent {
    type Error = ReservationEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(reservation_event_case_type)
            .ok_or(ReservationEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::ReservationEvent {}

impl StateSnapshot for state_v1::ReservationStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::ReservationStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::ReservationStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::ReservationStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::ReservationStateSnapshot {
    type Error = ReservationStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(ReservationStateSnapshotPayloadError)
    }
}

fn encode_reservation_event_case(event: &ReservationEventCase) -> Vec<u8> {
    match event {
        ReservationEventCase::Reserved(inner) => inner.encode_to_vec(),
        ReservationEventCase::TransferClaimAcquired(inner) => inner.encode_to_vec(),
        ReservationEventCase::TransferClaimSettled(inner) => inner.encode_to_vec(),
        ReservationEventCase::Released(inner) => inner.encode_to_vec(),
        ReservationEventCase::Shared(inner) => inner.encode_to_vec(),
    }
}

fn decode_reservation_event_case(
    event: EventData<'_>,
) -> Result<Option<ReservationEventCase>, ReservationEventPayloadError> {
    let Some(event) = decode_event_case::<v1::Reserved, ReservationEventCase>(&event)
        .or_else(|| decode_event_case::<v1::TransferClaimAcquired, ReservationEventCase>(&event))
        .or_else(|| decode_event_case::<v1::TransferClaimSettled, ReservationEventCase>(&event))
        .or_else(|| decode_event_case::<v1::Released, ReservationEventCase>(&event))
        .or_else(|| decode_event_case::<v1::Shared, ReservationEventCase>(&event))
    else {
        return Ok(None);
    };

    event.map(Some).map_err(ReservationEventPayloadError::Decode)
}

fn reservation_event_case_type(event: &ReservationEventCase) -> &'static str {
    match event {
        ReservationEventCase::Reserved(_) => event_type::<v1::Reserved>(),
        ReservationEventCase::TransferClaimAcquired(_) => event_type::<v1::TransferClaimAcquired>(),
        ReservationEventCase::TransferClaimSettled(_) => event_type::<v1::TransferClaimSettled>(),
        ReservationEventCase::Released(_) => event_type::<v1::Released>(),
        ReservationEventCase::Shared(_) => event_type::<v1::Shared>(),
    }
}

#[cfg(test)]
mod tests;
