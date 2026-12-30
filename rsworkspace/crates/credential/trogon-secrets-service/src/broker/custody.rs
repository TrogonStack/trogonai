//! The custody operation decider.
//!
//! Custody permits one operation per Acquisition. The operation stream is
//! claimed before any cache or material access, records refresh links and a
//! consumptive exchange reservation, and settles only from attributable
//! evidence. A replayed event never grants dispatch or provider I/O rights.

use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, WritePrecondition};
use trogonai_proto::secrets::broker::custody::state::v1alpha1::CustodyOperation;
use trogonai_proto::secrets::broker::custody::v1alpha1::{
    CredentialRefreshRef, CustodyOperationClaimed, CustodyOperationReceipt, CustodyOperationRef,
    custody_operation_event, custody_operation_receipt,
};
use trogonai_proto::secrets::broker::v1alpha1::{AcquiredAccessMetadata, AcquisitionFailure};

use super::codec::CustodyOperationEventEnvelope as CustodyOperationEvent;

/// The folded state of one custody operation stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum CustodyOperationState {
    /// No claim has been observed.
    #[default]
    Missing,
    /// The claimed operation and its settlement.
    Present(CustodyOperation),
}

impl CustodyOperationState {
    /// Returns the claimed operation, if any.
    pub fn present(&self) -> Option<&CustodyOperation> {
        match self {
            Self::Missing => None,
            Self::Present(operation) => Some(operation),
        }
    }

    /// Returns the operation reference fixed at claim time.
    pub fn operation_ref(&self) -> Option<&CustodyOperationRef> {
        self.present()?.receipt.as_option()?.operation.as_option()
    }

    /// Returns the metadata-only receipt for this operation.
    pub fn receipt(&self) -> Option<CustodyOperationReceipt> {
        self.present()?.receipt.as_option().cloned()
    }
}

/// Why an event cannot be folded into a custody operation stream.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CustodyOperationEvolveError {
    #[error("the custody operation stream has no claim")]
    MissingGenesis,
    #[error("a claim appeared after the custody operation stream started")]
    UnexpectedClaim,
    #[error("the event names a different custody operation")]
    ScopeMismatch,
    #[error("the event is not valid in the current custody operation state")]
    InvalidTransition,
    #[error("the event payload is missing")]
    MissingEvent,
    #[error("the event is missing a required field")]
    MissingField,
}

/// The settlement of a custody operation, without its credential material.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CustodyOperationOutcome {
    /// Custody acquired access.
    Succeeded,
    /// Custody could not acquire access.
    Failed,
}

impl Terminal for CustodyOperationState {
    type Outcome = CustodyOperationOutcome;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        match self.present()?.receipt.as_option()?.settlement.as_ref()? {
            custody_operation_receipt::Settlement::Succeeded(_) => Some(&CustodyOperationOutcome::Succeeded),
            custody_operation_receipt::Settlement::Failed(_) => Some(&CustodyOperationOutcome::Failed),
            _ => None,
        }
    }
}

impl Evolve<CustodyOperationEvent> for CustodyOperationState {
    type Error = CustodyOperationEvolveError;

    fn evolve(self, event: &CustodyOperationEvent) -> Result<Self, Self::Error> {
        let operation = event
            .0
            .operation
            .as_option()
            .ok_or(CustodyOperationEvolveError::MissingField)?;
        let payload = event
            .0
            .event
            .as_ref()
            .ok_or(CustodyOperationEvolveError::MissingEvent)?;
        match self {
            Self::Missing => match payload {
                custody_operation_event::Event::Claimed(claim) => claim_operation(operation, claim),
                _ => Err(CustodyOperationEvolveError::MissingGenesis),
            },
            Self::Present(mut current) => {
                let expected = current
                    .receipt
                    .as_option()
                    .and_then(|receipt| receipt.operation.as_option())
                    .ok_or(CustodyOperationEvolveError::MissingField)?;
                if expected != operation {
                    return Err(CustodyOperationEvolveError::ScopeMismatch);
                }
                let settlement = current
                    .receipt
                    .as_option()
                    .and_then(|receipt| receipt.settlement.clone())
                    .ok_or(CustodyOperationEvolveError::MissingField)?;
                match payload {
                    custody_operation_event::Event::Claimed(_) => Err(CustodyOperationEvolveError::UnexpectedClaim),
                    custody_operation_event::Event::RefreshLinked(refresh) => {
                        if !matches!(settlement, custody_operation_receipt::Settlement::Pending(_)) {
                            return Err(CustodyOperationEvolveError::InvalidTransition);
                        }
                        let refresh = (**refresh).clone();
                        if !valid_recovery_inputs(&refresh)
                            || current
                                .linked_refreshes
                                .iter()
                                .any(|previous| same_refresh(previous, &refresh))
                        {
                            return Err(CustodyOperationEvolveError::InvalidTransition);
                        }
                        current.linked_refreshes.push(refresh);
                        Ok(Self::Present(current))
                    }
                    custody_operation_event::Event::ConsumptiveExchangeReserved(_) => {
                        if !matches!(settlement, custody_operation_receipt::Settlement::Pending(_))
                            || current.consumptive_exchange_reserved
                        {
                            return Err(CustodyOperationEvolveError::InvalidTransition);
                        }
                        current.consumptive_exchange_reserved = true;
                        Ok(Self::Present(current))
                    }
                    custody_operation_event::Event::OutcomeUnknown(_) => {
                        if !matches!(settlement, custody_operation_receipt::Settlement::Pending(_)) {
                            return Err(CustodyOperationEvolveError::InvalidTransition);
                        }
                        set_settlement(
                            &mut current,
                            custody_operation_receipt::Settlement::OutcomeUnknown(Box::default()),
                        )?;
                        Ok(Self::Present(current))
                    }
                    custody_operation_event::Event::Succeeded(metadata) => {
                        if !matches!(
                            settlement,
                            custody_operation_receipt::Settlement::Pending(_)
                                | custody_operation_receipt::Settlement::OutcomeUnknown(_)
                        ) {
                            return Err(CustodyOperationEvolveError::InvalidTransition);
                        }
                        set_settlement(
                            &mut current,
                            custody_operation_receipt::Settlement::Succeeded(metadata.clone()),
                        )?;
                        Ok(Self::Present(current))
                    }
                    custody_operation_event::Event::Failed(failure) => {
                        if !matches!(
                            settlement,
                            custody_operation_receipt::Settlement::Pending(_)
                                | custody_operation_receipt::Settlement::OutcomeUnknown(_)
                        ) {
                            return Err(CustodyOperationEvolveError::InvalidTransition);
                        }
                        set_settlement(
                            &mut current,
                            custody_operation_receipt::Settlement::Failed(failure.clone()),
                        )?;
                        Ok(Self::Present(current))
                    }
                }
            }
        }
    }
}

fn claim_operation(
    operation: &CustodyOperationRef,
    claim: &CustodyOperationClaimed,
) -> Result<CustodyOperationState, CustodyOperationEvolveError> {
    if claim.correlation_id.as_option().is_none()
        || operation.acquisition_ref.as_option().is_none()
        || operation.credential_operation_id.as_option().is_none()
    {
        return Err(CustodyOperationEvolveError::MissingField);
    }
    Ok(CustodyOperationState::Present(CustodyOperation {
        receipt: MessageField::some(CustodyOperationReceipt {
            operation: MessageField::some(operation.clone()),
            settlement: Some(custody_operation_receipt::Settlement::Pending(Box::default())),
        }),
        claim: MessageField::some(claim.clone()),
        linked_refreshes: Vec::new(),
        consumptive_exchange_reserved: false,
    }))
}

fn set_settlement(
    operation: &mut CustodyOperation,
    settlement: custody_operation_receipt::Settlement,
) -> Result<(), CustodyOperationEvolveError> {
    let mut receipt = operation
        .receipt
        .as_option()
        .cloned()
        .ok_or(CustodyOperationEvolveError::MissingField)?;
    receipt.settlement = Some(settlement);
    operation.receipt = MessageField::some(receipt);
    Ok(())
}

/// Why a custody operation command cannot be decided.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CustodyOperationCommandError {
    #[error("the custody operation already exists")]
    AlreadyExists,
    #[error("the custody operation does not exist")]
    Missing,
    #[error("the custody operation is not in a state that accepts this command")]
    WrongState,
    #[error("the command is missing a required field")]
    MissingField,
    #[error("the command names a different custody operation")]
    ScopeMismatch,
}

fn present(state: &CustodyOperationState) -> Result<&CustodyOperation, CustodyOperationCommandError> {
    state.present().ok_or(CustodyOperationCommandError::Missing)
}

fn require_ref(
    state: &CustodyOperationState,
    operation: &CustodyOperationRef,
) -> Result<(), CustodyOperationCommandError> {
    if state.operation_ref() == Some(operation) {
        Ok(())
    } else {
        Err(CustodyOperationCommandError::ScopeMismatch)
    }
}

fn pending(state: &CustodyOperation) -> Result<(), CustodyOperationCommandError> {
    match state
        .receipt
        .as_option()
        .and_then(|receipt| receipt.settlement.as_ref())
    {
        Some(custody_operation_receipt::Settlement::Pending(_)) => Ok(()),
        _ => Err(CustodyOperationCommandError::WrongState),
    }
}

/// Claims one custody operation before any cache or material access.
#[derive(Clone, Debug)]
pub struct ClaimCustodyOperation {
    pub stream_id: String,
    pub operation: CustodyOperationRef,
    pub correlation_id: trogonai_proto::connections::types::v1alpha1::AuditCorrelationId,
}

impl Decider for ClaimCustodyOperation {
    type StreamId = str;
    type State = CustodyOperationState;
    type Event = CustodyOperationEvent;
    type DecideError = CustodyOperationCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(CustodyOperationCommandError::AlreadyExists);
        }
        Ok(Decision::event(CustodyOperationEvent::from_parts(
            command.operation.clone(),
            custody_operation_event::Event::Claimed(Box::new(CustodyOperationClaimed {
                correlation_id: MessageField::some(command.correlation_id.clone()),
            })),
        )))
    }
}

/// Links a refresh owned by a credential stream before relying on it.
#[derive(Clone, Debug)]
pub struct LinkCustodyRefresh {
    pub stream_id: String,
    pub operation: CustodyOperationRef,
    pub refresh: CredentialRefreshRef,
}

impl Decider for LinkCustodyRefresh {
    type StreamId = str;
    type State = CustodyOperationState;
    type Event = CustodyOperationEvent;
    type DecideError = CustodyOperationCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let current = present(state)?;
        require_ref(state, &command.operation)?;
        pending(current)?;
        if !valid_recovery_inputs(&command.refresh) {
            return Err(CustodyOperationCommandError::MissingField);
        }
        if current
            .linked_refreshes
            .iter()
            .any(|previous| same_refresh(previous, &command.refresh))
        {
            return Err(CustodyOperationCommandError::WrongState);
        }
        Ok(Decision::event(CustodyOperationEvent::from_parts(
            command.operation.clone(),
            custody_operation_event::Event::RefreshLinked(Box::new(command.refresh.clone())),
        )))
    }
}

fn same_refresh(left: &CredentialRefreshRef, right: &CredentialRefreshRef) -> bool {
    left.resource_parent == right.resource_parent
        && left.secret_ref == right.secret_ref
        && left.refresh_operation_id == right.refresh_operation_id
}

fn valid_recovery_inputs(refresh: &CredentialRefreshRef) -> bool {
    refresh.recovery_inputs.as_option().is_none_or(|inputs| {
        inputs.original_store_version > 0
            && inputs.expected_bundle_generation > 0
            && inputs.fence > 0
            && inputs.granted_authority.is_set()
    })
}

/// Reserves a provider exchange that can spend an assertion or rotate authority.
#[derive(Clone, Debug)]
pub struct ReserveConsumptiveExchange {
    pub stream_id: String,
    pub operation: CustodyOperationRef,
}

impl Decider for ReserveConsumptiveExchange {
    type StreamId = str;
    type State = CustodyOperationState;
    type Event = CustodyOperationEvent;
    type DecideError = CustodyOperationCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let current = present(state)?;
        require_ref(state, &command.operation)?;
        pending(current)?;
        if current.consumptive_exchange_reserved {
            return Err(CustodyOperationCommandError::WrongState);
        }
        Ok(Decision::event(CustodyOperationEvent::from_parts(
            command.operation.clone(),
            custody_operation_event::Event::ConsumptiveExchangeReserved(Box::default()),
        )))
    }
}

/// Records that a custody effect or settlement may be outstanding.
#[derive(Clone, Debug)]
pub struct RecordCustodyOutcomeUnknown {
    pub stream_id: String,
    pub operation: CustodyOperationRef,
}

impl Decider for RecordCustodyOutcomeUnknown {
    type StreamId = str;
    type State = CustodyOperationState;
    type Event = CustodyOperationEvent;
    type DecideError = CustodyOperationCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let current = present(state)?;
        require_ref(state, &command.operation)?;
        pending(current)?;
        Ok(Decision::event(CustodyOperationEvent::from_parts(
            command.operation.clone(),
            custody_operation_event::Event::OutcomeUnknown(Box::default()),
        )))
    }
}

/// Records a validated custody success.
#[derive(Clone, Debug)]
pub struct RecordCustodySucceeded {
    pub stream_id: String,
    pub operation: CustodyOperationRef,
    pub access_metadata: AcquiredAccessMetadata,
}

impl Decider for RecordCustodySucceeded {
    type StreamId = str;
    type State = CustodyOperationState;
    type Event = CustodyOperationEvent;
    type DecideError = CustodyOperationCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let current = present(state)?;
        require_ref(state, &command.operation)?;
        match current
            .receipt
            .as_option()
            .and_then(|receipt| receipt.settlement.as_ref())
        {
            Some(
                custody_operation_receipt::Settlement::Pending(_)
                | custody_operation_receipt::Settlement::OutcomeUnknown(_),
            ) => {}
            _ => return Err(CustodyOperationCommandError::WrongState),
        }
        Ok(Decision::event(CustodyOperationEvent::from_parts(
            command.operation.clone(),
            custody_operation_event::Event::Succeeded(Box::new(command.access_metadata.clone())),
        )))
    }
}

/// Records a definitive custody failure.
#[derive(Clone, Debug)]
pub struct RecordCustodyFailed {
    pub stream_id: String,
    pub operation: CustodyOperationRef,
    pub failure: AcquisitionFailure,
}

impl Decider for RecordCustodyFailed {
    type StreamId = str;
    type State = CustodyOperationState;
    type Event = CustodyOperationEvent;
    type DecideError = CustodyOperationCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let current = present(state)?;
        require_ref(state, &command.operation)?;
        match current
            .receipt
            .as_option()
            .and_then(|receipt| receipt.settlement.as_ref())
        {
            Some(
                custody_operation_receipt::Settlement::Pending(_)
                | custody_operation_receipt::Settlement::OutcomeUnknown(_),
            ) => {}
            _ => return Err(CustodyOperationCommandError::WrongState),
        }
        Ok(Decision::event(CustodyOperationEvent::from_parts(
            command.operation.clone(),
            custody_operation_event::Event::Failed(Box::new(command.failure.clone())),
        )))
    }
}

#[cfg(test)]
mod tests;
