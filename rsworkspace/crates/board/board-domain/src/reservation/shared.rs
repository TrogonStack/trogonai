use super::{ReservationError, ReservationState, v1};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};

/// Marks `key` as relied on by a second write for its `owner`.
///
/// A write that reserves a key with a fingerprint can give it back while no other write relies on
/// it. A second write for the same owner shares the key before its own append, which drops that
/// fingerprint, so the first write can no longer release the key under the second one.
pub struct ShareReservation<'a> {
    pub key: &'a str,
    pub owner: &'a str,
}

impl Decider for ShareReservation<'_> {
    type StreamId = str;
    type State = ReservationState;
    type Event = v1::ReservationEvent;
    type DecideError = ReservationError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        self.key
    }

    fn decide(state: Active<'_, ReservationState>, cmd: &Self) -> Result<Decision<Self>, ReservationError> {
        if let Some(provisional) = state.0.provisional.as_option() {
            return Err(ReservationError::AlreadyReserved {
                owner: provisional.transfer_id.clone(),
            });
        }
        let owner = state.owner().ok_or(ReservationError::NotHeld)?;
        if owner != cmd.owner {
            return Err(ReservationError::AlreadyReserved { owner: owner.into() });
        }
        if state.0.fingerprint.is_none() {
            return Err(ReservationError::AlreadyHeld);
        }
        Ok(Decision::event(v1::ReservationEvent {
            event: Some(v1::Shared { owner: owner.into() }.into()),
        }))
    }
}
