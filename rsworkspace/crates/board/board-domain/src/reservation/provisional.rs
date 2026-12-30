use super::{ReservationError, ReservationState, v1};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClaimAction {
    Acquire,
    Adopt,
    Finalize,
    Release,
}

pub struct TransferClaim<'a> {
    pub key: &'a str,
    pub owner: &'a str,
    pub transfer: &'a str,
    pub action: ClaimAction,
}

impl Decider for TransferClaim<'_> {
    type StreamId = str;
    type State = ReservationState;
    type Event = v1::ReservationEvent;
    type DecideError = ReservationError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        self.key
    }

    fn decide(state: Active<'_, ReservationState>, cmd: &Self) -> Result<Decision<Self>, ReservationError> {
        let claim = v1::TransferClaim {
            transfer_id: cmd.transfer.into(),
            owner: cmd.owner.into(),
        };
        if let Some(prior) = state
            .0
            .settled
            .iter()
            .find(|entry| entry.claim.transfer_id == cmd.transfer)
        {
            if *prior.claim != claim {
                return Err(ReservationError::Invalid);
            }
            return Err(match (&cmd.action, prior.accepted) {
                (ClaimAction::Acquire | ClaimAction::Adopt | ClaimAction::Finalize, true)
                | (ClaimAction::Release, false) => ReservationError::AlreadyHeld,
                (ClaimAction::Acquire | ClaimAction::Adopt | ClaimAction::Finalize, false) => {
                    ReservationError::Cancelled
                }
                _ => ReservationError::Invalid,
            });
        }
        let active = state.0.provisional.as_option();
        let outcome = match cmd.action {
            ClaimAction::Acquire | ClaimAction::Adopt => {
                if active == Some(&claim) {
                    return Err(ReservationError::AlreadyHeld);
                }
                if let Some(active) = active {
                    return Err(ReservationError::AlreadyReserved {
                        owner: active.transfer_id.clone(),
                    });
                }
                if let Some(owner) = state.owner()
                    && (cmd.action != ClaimAction::Adopt || owner != cmd.owner)
                {
                    return Err(ReservationError::AlreadyReserved { owner: owner.into() });
                }
                v1::TransferClaimAcquired { claim: claim.into() }.into()
            }
            ClaimAction::Release
                if active.is_some_and(|current| current.transfer_id == cmd.transfer && current != &claim) =>
            {
                return Err(ReservationError::Invalid);
            }
            ClaimAction::Finalize if active != Some(&claim) => return Err(ReservationError::Invalid),
            ClaimAction::Finalize | ClaimAction::Release => v1::TransferClaimSettled {
                claim: claim.into(),
                accepted: matches!(cmd.action, ClaimAction::Finalize),
            }
            .into(),
        };
        Ok(Decision::event(v1::ReservationEvent { event: Some(outcome) }))
    }
}
