//! Decider-owned uniqueness reservations.
//!
//! Per-subject optimistic concurrency cannot enforce an invariant that spans subjects, such as
//! "one external connector location has one native root" or "one message id lives in one thread".
//! Each unique key therefore owns a subject of its own, and the first owner to append `Reserved`
//! wins. Concurrent claimants race on that one subject, so the loser observes the winner through
//! the shared decider runtime instead of through a lookup projection.
//!
//! The owner can give a key back with [`ReleaseCommand`] when the write the reservation guarded was
//! refused before it could land, so a key never stays held by an owner that never wrote. A write
//! that must not give back a key another write for the same owner still relies on releases with the
//! fingerprint it reserved with, and that other write shares the key first with [`ShareReservation`].

use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogonai_board_coordination_proto::reservations::{ReservationEventCase, state_v1, v1};

mod provisional;
mod shared;
pub use provisional::{ClaimAction, TransferClaim};
pub use shared::ShareReservation;

/// Reserves `key` for `owner`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReservationCommand {
    pub key: String,
    pub owner: String,
    pub fingerprint: Option<[u8; 32]>,
}

/// Releases `key`, which only its current `owner` can do.
///
/// With a `fingerprint`, the release only lands while the key still carries the fingerprint it was
/// reserved with and no transfer claim relies on it, so no other write for the owner depends on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseCommand {
    pub key: String,
    pub owner: String,
    pub fingerprint: Option<[u8; 32]>,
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
    #[error("reservation attempt cancelled")]
    Cancelled,
    /// Nobody holds the key, so there is nothing to release.
    #[error("reservation is not held")]
    NotHeld,
    /// Another write for the same owner relies on the key, so a fingerprinted release leaves it held.
    #[error("reservation is shared with another write for the same owner")]
    Shared,
    #[error("invalid reservation event")]
    Invalid,
}

/// The current owner of one reservation key, if any.
#[derive(Clone, Debug, Default, PartialEq)]
#[repr(transparent)]
pub struct ReservationState(state_v1::ReservationStateSnapshot);

impl ReservationState {
    pub fn owner(&self) -> Option<&str> {
        self.0.owner.as_deref()
    }
}

fn check_fingerprint(fingerprint: Option<&[u8]>) -> Result<(), ReservationError> {
    if fingerprint.is_some_and(|bytes| bytes.len() != 32) {
        return Err(ReservationError::Invalid);
    }
    Ok(())
}

impl TryFrom<state_v1::ReservationStateSnapshot> for ReservationState {
    type Error = ReservationError;

    fn try_from(value: state_v1::ReservationStateSnapshot) -> Result<Self, Self::Error> {
        check_fingerprint(value.fingerprint.as_deref())?;
        let mut transfers = std::collections::BTreeSet::new();
        if let Some(active) = value.provisional.as_option() {
            if value.owner.as_ref().is_some_and(|owner| owner != &active.owner) {
                return Err(ReservationError::Invalid);
            }
            transfers.insert(&active.transfer_id);
        }
        for prior in &value.settled {
            let claim = prior.claim.as_option().ok_or(ReservationError::Invalid)?;
            if !transfers.insert(&claim.transfer_id) {
                return Err(ReservationError::Invalid);
            }
        }
        Ok(Self(value))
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

    fn evolve(self, event: &v1::ReservationEvent) -> Result<Self, ReservationError> {
        let mut state = self;
        match &event.event {
            Some(ReservationEventCase::Reserved(reserved)) => {
                if state.0.owner.is_some() || state.0.provisional.is_set() {
                    return Err(ReservationError::Invalid);
                }
                check_fingerprint(reserved.fingerprint.as_deref())?;
                state.0.owner = Some(reserved.owner.clone());
                state.0.fingerprint.clone_from(&reserved.fingerprint);
                Ok(state)
            }
            Some(ReservationEventCase::TransferClaimAcquired(event)) => {
                let claim = event.claim.as_option().ok_or(ReservationError::Invalid)?;
                if state.0.provisional.is_set()
                    || state.owner().is_some_and(|owner| owner != claim.owner)
                    || state
                        .0
                        .settled
                        .iter()
                        .any(|prior| prior.claim.transfer_id == claim.transfer_id)
                {
                    return Err(ReservationError::Invalid);
                }
                state.0.provisional = Some(claim.clone()).into();
                Ok(state)
            }
            Some(ReservationEventCase::TransferClaimSettled(event)) => {
                let claim = event.claim.as_option().ok_or(ReservationError::Invalid)?;
                if state
                    .0
                    .settled
                    .iter()
                    .any(|prior| prior.claim.transfer_id == claim.transfer_id)
                {
                    return Err(ReservationError::Invalid);
                }
                let active = state.0.provisional.as_option();
                if active.is_some_and(|prior| prior.transfer_id == claim.transfer_id && prior != claim) {
                    return Err(ReservationError::Invalid);
                }
                if event.accepted {
                    if active != Some(claim) {
                        return Err(ReservationError::Invalid);
                    }
                    state.0.owner = Some(claim.owner.clone());
                }
                if active == Some(claim) {
                    state.0.provisional = Default::default();
                }
                state.0.settled.push(*event.clone());
                Ok(state)
            }
            Some(ReservationEventCase::Shared(shared)) => {
                if state.0.owner.as_deref() != Some(shared.owner.as_str()) || state.0.fingerprint.is_none() {
                    return Err(ReservationError::Invalid);
                }
                state.0.fingerprint = None;
                Ok(state)
            }
            Some(ReservationEventCase::Released(released)) => {
                if state.0.owner.as_deref() != Some(released.owner.as_str()) {
                    return Err(ReservationError::Invalid);
                }
                state.0.owner = None;
                Ok(state)
            }
            None => Err(ReservationError::Invalid),
        }
    }
}

impl Terminal for ReservationState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, ReservationError> {
        if let Some(provisional) = state.0.provisional.as_option() {
            return Err(ReservationError::AlreadyReserved {
                owner: provisional.transfer_id.clone(),
            });
        }
        match state.owner() {
            None => Ok(Decision::event(v1::ReservationEvent {
                event: Some(
                    v1::Reserved {
                        owner: command.owner.clone(),
                        fingerprint: command.fingerprint.map(|bytes| bytes.to_vec()),
                    }
                    .into(),
                ),
            })),
            Some(owner)
                if owner == command.owner
                    && state.0.fingerprint.as_deref().is_none_or(|prior| {
                        Some(prior) == command.fingerprint.as_ref().map(|bytes| bytes.as_slice())
                    }) =>
            {
                Err(ReservationError::AlreadyHeld)
            }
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, ReservationError> {
        match state.owner() {
            Some(owner)
                if owner == command.owner
                    && command.fingerprint.is_some_and(|fingerprint| {
                        state.0.provisional.is_set() || state.0.fingerprint.as_deref() != Some(fingerprint.as_slice())
                    }) =>
            {
                Err(ReservationError::Shared)
            }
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
