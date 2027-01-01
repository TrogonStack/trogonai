use std::convert::Infallible;

use serde::{Deserialize, Serialize};
use trogon_decider_runtime::{
    Active, Decider, Decision, EventData, EventDecode, EventEncode, EventIdentity, EventType, Evolve, Terminal,
    TerminalCheck, WritePrecondition,
};
use trogonai_connections_proto::control::v1alpha1::{ControlRequestPhase, ControlRequestRecord};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;

use super::ReservationState;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct ReservationSnapshot {
    pub(super) candidate: SecretRef,
    pub(super) receipt: ControlRequestRecord,
    pub(super) state: ReservationState,
}

impl ReservationSnapshot {
    fn validate(&self) -> Result<(), LifecycleError> {
        let phase = self.receipt.phase.as_known();
        let valid_state = match &self.state {
            ReservationState::Accepted => is_pending(phase),
            ReservationState::InProgress { owner, expires_at } => {
                is_pending(phase) && !owner.is_empty() && *expires_at > 0
            }
            ReservationState::Settled => reservation_terminal_reason(phase).is_some(),
        };
        if self.candidate.id.is_empty()
            || !valid_state
            || self.receipt.failure.is_set() != (phase == Some(ControlRequestPhase::Failed))
        {
            return Err(LifecycleError::InvalidTransition);
        }
        Ok(())
    }

    fn validate_acceptance(&self) -> Result<(), LifecycleError> {
        if self.state != ReservationState::Accepted
            || self.receipt.phase.as_known() != Some(ControlRequestPhase::Accepted)
        {
            return Err(LifecycleError::InvalidTransition);
        }
        self.validate()
    }

    fn require_owner(&self, owner: &[u8]) -> Result<(), LifecycleError> {
        if matches!(&self.state, ReservationState::InProgress { owner: current, .. } if current == owner) {
            Ok(())
        } else {
            Err(LifecycleError::OwnerMismatch)
        }
    }

    fn require_receipt_identity(&self, receipt: &ControlRequestRecord) -> Result<(), LifecycleError> {
        if receipt.request_id == self.receipt.request_id
            && receipt.action == self.receipt.action
            && receipt.connection == self.receipt.connection
            && receipt.resource_parent == self.receipt.resource_parent
            && receipt.authorization_attempt == self.receipt.authorization_attempt
            && receipt.accepted_at == self.receipt.accepted_at
        {
            Ok(())
        } else {
            Err(LifecycleError::InvalidReceipt)
        }
    }
}

fn is_pending(phase: Option<ControlRequestPhase>) -> bool {
    matches!(
        phase,
        Some(ControlRequestPhase::Accepted | ControlRequestPhase::OutcomeUnknown)
    )
}

fn reservation_terminal_reason(
    phase: Option<ControlRequestPhase>,
) -> Option<StaticCredentialReservationTerminalReason> {
    match phase? {
        ControlRequestPhase::Committed => Some(StaticCredentialReservationTerminalReason::Committed),
        ControlRequestPhase::Failed => Some(StaticCredentialReservationTerminalReason::Failed),
        ControlRequestPhase::Unspecified | ControlRequestPhase::Accepted | ControlRequestPhase::OutcomeUnknown => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum LifecycleState {
    #[default]
    Empty,
    Present(Box<ReservationSnapshot>),
}

impl LifecycleState {
    pub(super) fn present(&self) -> Option<&ReservationSnapshot> {
        match self {
            Self::Empty => None,
            Self::Present(snapshot) => Some(snapshot),
        }
    }

    fn require_empty(&self) -> Result<(), LifecycleError> {
        match self {
            Self::Empty => Ok(()),
            Self::Present(_) => Err(LifecycleError::AlreadyAccepted),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StaticCredentialReservationTerminalReason {
    Committed,
    Failed,
}

impl Terminal for LifecycleState {
    type Reason = StaticCredentialReservationTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        reservation_terminal_reason(state.present()?.receipt.phase.as_known())
    }
}

impl Evolve<LifecycleEvent> for LifecycleState {
    type Error = LifecycleError;

    fn evolve(self, event: &LifecycleEvent) -> Result<Self, Self::Error> {
        match event {
            LifecycleEvent::Accepted(snapshot) => {
                self.require_empty()?;
                snapshot.validate_acceptance()?;
                Ok(Self::Present(snapshot.clone()))
            }
            LifecycleEvent::Imported(snapshot) => {
                self.require_empty()?;
                snapshot.validate()?;
                Ok(Self::Present(snapshot.clone()))
            }
            LifecycleEvent::Updated(transition) => {
                let Self::Present(mut snapshot) = self else {
                    return Err(LifecycleError::NotAccepted);
                };
                transition.apply(&mut snapshot)?;
                Ok(Self::Present(snapshot))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum ReservationTransition {
    Claim {
        owner: Vec<u8>,
        now_seconds: i64,
        expires_at: i64,
    },
    Release {
        owner: Vec<u8>,
        receipt: ControlRequestRecord,
    },
    Settle {
        owner: Vec<u8>,
        receipt: ControlRequestRecord,
    },
}

impl ReservationTransition {
    fn validate_input(&self) -> Result<(), LifecycleError> {
        match self {
            Self::Claim {
                owner,
                now_seconds,
                expires_at,
            } => {
                if owner.is_empty() || *now_seconds <= 0 || expires_at <= now_seconds {
                    return Err(LifecycleError::InvalidTransition);
                }
            }
            Self::Release { owner, receipt } | Self::Settle { owner, receipt } => {
                let phase = receipt.phase.as_known();
                let valid_phase = match self {
                    Self::Release { .. } => is_pending(phase),
                    _ => reservation_terminal_reason(phase).is_some(),
                };
                if owner.is_empty()
                    || !valid_phase
                    || receipt.failure.is_set() != (phase == Some(ControlRequestPhase::Failed))
                {
                    return Err(LifecycleError::InvalidReceipt);
                }
            }
        }
        Ok(())
    }

    fn require_current(&self, snapshot: &ReservationSnapshot) -> Result<(), LifecycleError> {
        match self {
            Self::Claim { owner, now_seconds, .. } => match &snapshot.state {
                ReservationState::InProgress {
                    owner: incumbent,
                    expires_at,
                } if incumbent != owner && expires_at > now_seconds => Err(LifecycleError::Busy),
                _ => Ok(()),
            },
            Self::Release { owner, receipt } | Self::Settle { owner, receipt } => {
                snapshot.require_owner(owner)?;
                snapshot.require_receipt_identity(receipt)
            }
        }
    }

    fn apply(&self, snapshot: &mut ReservationSnapshot) -> Result<(), LifecycleError> {
        self.validate_input()?;
        self.require_current(snapshot)?;
        match self {
            Self::Claim { owner, expires_at, .. } => {
                if snapshot.state == ReservationState::Settled {
                    return Err(LifecycleError::Settled);
                }
                snapshot.state = ReservationState::InProgress {
                    owner: owner.clone(),
                    expires_at: *expires_at,
                };
            }
            Self::Release { receipt, .. } => {
                snapshot.state = ReservationState::Accepted;
                snapshot.receipt = receipt.clone();
            }
            Self::Settle { receipt, .. } => {
                snapshot.state = ReservationState::Settled;
                snapshot.receipt = receipt.clone();
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(super) enum LifecycleError {
    #[error("static reservation has already been accepted")]
    AlreadyAccepted,
    #[error("static reservation has not been accepted")]
    NotAccepted,
    #[error("static reservation has a live owner")]
    Busy,
    #[error("static reservation is settled")]
    Settled,
    #[error("static reservation owner does not match")]
    OwnerMismatch,
    #[error("static reservation receipt does not match the request or transition")]
    InvalidReceipt,
    #[error("invalid static reservation transition")]
    InvalidTransition,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum LifecycleEvent {
    Accepted(Box<ReservationSnapshot>),
    Imported(Box<ReservationSnapshot>),
    Updated(Box<ReservationTransition>),
}

impl LifecycleEvent {
    fn name(&self) -> &'static str {
        match self {
            Self::Accepted(_) => ACCEPTED,
            Self::Imported(_) => IMPORTED,
            Self::Updated(transition) => match transition.as_ref() {
                ReservationTransition::Claim { .. } => CLAIMED,
                ReservationTransition::Release { .. } => RELEASED,
                ReservationTransition::Settle { .. } => SETTLED,
            },
        }
    }
}

impl EventIdentity for LifecycleEvent {}

impl EventType for LifecycleEvent {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(self.name())
    }
}

impl EventEncode for LifecycleEvent {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum LifecycleDecodeError {
    #[error("invalid static reservation event payload: {0}")]
    Payload(#[from] serde_json::Error),
    #[error("static reservation event type does not match its payload")]
    EventTypeMismatch,
}

impl EventDecode for LifecycleEvent {
    type Error = LifecycleDecodeError;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        let decoded: Self = serde_json::from_slice(event.payload)?;
        if event.event_type != decoded.name() {
            return Err(LifecycleDecodeError::EventTypeMismatch);
        }
        Ok(Some(decoded))
    }
}

pub(super) struct AcceptReservation {
    stream_id: String,
    snapshot: ReservationSnapshot,
}

impl AcceptReservation {
    pub(super) fn new(stream_id: String, snapshot: ReservationSnapshot) -> Result<Self, LifecycleError> {
        snapshot.validate_acceptance()?;
        Ok(Self { stream_id, snapshot })
    }
}

impl Decider for AcceptReservation {
    type StreamId = str;
    type State = LifecycleState;
    type Event = LifecycleEvent;
    type DecideError = LifecycleError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.require_empty()?;
        Ok(Decision::event(LifecycleEvent::Accepted(Box::new(
            command.snapshot.clone(),
        ))))
    }
}

pub(super) struct ImportLegacyReservation {
    stream_id: String,
    snapshot: ReservationSnapshot,
}

impl ImportLegacyReservation {
    pub(super) fn new(stream_id: String, snapshot: ReservationSnapshot) -> Result<Self, LifecycleError> {
        snapshot.validate()?;
        Ok(Self { stream_id, snapshot })
    }
}

impl Decider for ImportLegacyReservation {
    type StreamId = str;
    type State = LifecycleState;
    type Event = LifecycleEvent;
    type DecideError = LifecycleError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.require_empty()?;
        Ok(Decision::event(LifecycleEvent::Imported(Box::new(
            command.snapshot.clone(),
        ))))
    }
}

pub(super) struct UpdateReservation {
    stream_id: String,
    transition: ReservationTransition,
}

impl UpdateReservation {
    pub(super) fn new(stream_id: String, transition: ReservationTransition) -> Result<Self, LifecycleError> {
        transition.validate_input()?;
        Ok(Self { stream_id, transition })
    }
}

impl Decider for UpdateReservation {
    type StreamId = str;
    type State = LifecycleState;
    type Event = LifecycleEvent;
    type DecideError = LifecycleError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let snapshot = state.present().ok_or(LifecycleError::NotAccepted)?;
        command.transition.require_current(snapshot)?;
        Ok(Decision::event(LifecycleEvent::Updated(Box::new(
            command.transition.clone(),
        ))))
    }
}

mod constants;
use constants::{ACCEPTED, CLAIMED, IMPORTED, RELEASED, SETTLED};

#[cfg(test)]
mod tests;
