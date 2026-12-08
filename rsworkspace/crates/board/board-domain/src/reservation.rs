//! Decider-owned uniqueness reservations.
//!
//! Per-subject optimistic concurrency cannot enforce an invariant that spans subjects, such as
//! "one external connector location has one native root" or "one message id lives in one thread".
//! Each unique key therefore owns a subject of its own, and the first owner to append `Reserved`
//! wins. Concurrent claimants race on that one subject, so the loser observes the winner through
//! the shared decider runtime instead of through a lookup projection.
//!
//! The owner can give a key back with [`ReleaseCommand`] when the write the reservation guarded was
//! refused before it could land, so a key never stays held by an owner that never wrote.

use trogon_decider::{Decider, Decision, Evolve, WritePrecondition};
use trogonai_proto::board::reservations::{ReservationEventCase, state_v1, v1};

/// Reserves `key` for `owner`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReservationCommand {
    pub key: String,
    pub owner: String,
}

/// Releases `key`, which only its current `owner` can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseCommand {
    pub key: String,
    pub owner: String,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReservationError {
    /// The caller already owns the reservation. No event is emitted; callers treat this as success,
    /// the same way `AlreadyApplied` is treated for idempotent Thread commands. `Events` cannot be
    /// empty, so an idempotent replay is expressed as a typed outcome rather than an empty batch.
    #[error("reservation is already held by the same owner")]
    AlreadyHeld,
    #[error("reservation is held by {owner}")]
    AlreadyReserved { owner: String },
    /// Nobody holds the key, so there is nothing to release.
    #[error("reservation is not held")]
    NotHeld,
    #[error("invalid reservation event")]
    Invalid,
}

/// The current owner of one reservation key, if any.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReservationState(pub state_v1::ReservationStateSnapshot);

impl ReservationState {
    pub fn owner(&self) -> Option<&str> {
        self.0.owner.as_deref()
    }
}

impl From<state_v1::ReservationStateSnapshot> for ReservationState {
    fn from(value: state_v1::ReservationStateSnapshot) -> Self {
        Self(value)
    }
}

impl AsRef<state_v1::ReservationStateSnapshot> for ReservationState {
    fn as_ref(&self) -> &state_v1::ReservationStateSnapshot {
        &self.0
    }
}

impl trogon_decider::StateSnapshot for ReservationState {
    type Payload = state_v1::ReservationStateSnapshot;
}

impl Evolve<v1::ReservationEvent> for ReservationState {
    type Error = ReservationError;

    fn evolve(mut self, event: &v1::ReservationEvent) -> Result<Self, ReservationError> {
        match &event.event {
            Some(ReservationEventCase::Reserved(reserved)) => {
                if self.0.owner.is_some() {
                    return Err(ReservationError::Invalid);
                }
                self.0.owner = Some(reserved.owner.clone());
                Ok(self)
            }
            Some(ReservationEventCase::Released(released)) => {
                if self.0.owner.as_deref() != Some(released.owner.as_str()) {
                    return Err(ReservationError::Invalid);
                }
                self.0.owner = None;
                Ok(self)
            }
            None => Err(ReservationError::Invalid),
        }
    }
}

impl Decider for ReservationCommand {
    type StreamId = str;
    type State = ReservationState;
    type Event = v1::ReservationEvent;
    type DecideError = ReservationError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.key
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, ReservationError> {
        match state.owner() {
            None => Ok(Decision::event(v1::ReservationEvent {
                event: Some(
                    v1::Reserved {
                        owner: command.owner.clone(),
                    }
                    .into(),
                ),
            })),
            Some(owner) if owner == command.owner => Err(ReservationError::AlreadyHeld),
            Some(owner) => Err(ReservationError::AlreadyReserved {
                owner: owner.to_owned(),
            }),
        }
    }
}

impl Decider for ReleaseCommand {
    type StreamId = str;
    type State = ReservationState;
    type Event = v1::ReservationEvent;
    type DecideError = ReservationError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.key
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, ReservationError> {
        match state.owner() {
            Some(owner) if owner == command.owner => Ok(Decision::event(v1::ReservationEvent {
                event: Some(
                    v1::Released {
                        owner: command.owner.clone(),
                    }
                    .into(),
                ),
            })),
            Some(owner) => Err(ReservationError::AlreadyReserved {
                owner: owner.to_owned(),
            }),
            None => Err(ReservationError::NotHeld),
        }
    }
}

#[cfg(test)]
mod tests;
