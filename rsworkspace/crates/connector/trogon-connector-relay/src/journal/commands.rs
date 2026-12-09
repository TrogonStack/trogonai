use trogon_decider_runtime::{Decider, Decision, WritePrecondition};

use super::event::{AcceptanceRecorded, Claimed, OwnerFenced, RelayInvocationEvent, SendIntent, Terminal};
use super::key::{RelayAuditEvent, RelayInvocationKey};
use super::state::{RelayEvolveError, RelayInvocationState, RelayPhase, TerminalOutcome};
use crate::execution::AcceptanceAcknowledgement;

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RelayCommandError {
    #[error("binding id is required")]
    MissingBinding,
    #[error("owner fence is required")]
    MissingOwnerFence,
    #[error("acceptance acknowledgement is for another invocation")]
    InvalidAcceptance,
    #[error("terminal result is required")]
    MissingResult,
    #[error("owner fence does not match the current owner")]
    OwnerFenceMismatch,
    #[error("restore epoch does not match the current authority")]
    RestoreEpochMismatch,
    #[error("journal state is invalid: {0}")]
    State(#[from] RelayEvolveError),
    #[error("command is not valid in the current phase")]
    InvalidPhase,
}

#[derive(Clone, Debug)]
pub struct ClaimInvocation {
    key: RelayInvocationKey,
    pub binding_id: String,
    pub owner_fence: u64,
    pub restore_epoch: u64,
    pub max_acknowledged_expiry: Option<i64>,
    stream_id: String,
}

impl ClaimInvocation {
    pub fn new(key: RelayInvocationKey, binding_id: impl Into<String>, owner_fence: u64) -> Self {
        let stream_id = key.stream_id();
        Self {
            key,
            binding_id: binding_id.into(),
            owner_fence,
            restore_epoch: 0,
            max_acknowledged_expiry: None,
            stream_id,
        }
    }

    #[must_use]
    pub const fn with_restore_epoch(mut self, restore_epoch: u64) -> Self {
        self.restore_epoch = restore_epoch;
        self
    }

    #[must_use]
    pub const fn with_max_acknowledged_expiry(mut self, max_acknowledged_expiry: i64) -> Self {
        self.max_acknowledged_expiry = Some(max_acknowledged_expiry);
        self
    }
}

impl ClaimInvocation {
    pub const fn key(&self) -> &RelayInvocationKey {
        &self.key
    }
}

impl Decider for ClaimInvocation {
    type StreamId = str;
    type State = RelayInvocationState;
    type Event = RelayInvocationEvent;
    type DecideError = RelayCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.phase() != RelayPhase::Missing {
            return Err(RelayCommandError::InvalidPhase);
        }
        if command.binding_id.is_empty() {
            return Err(RelayCommandError::MissingBinding);
        }
        if command.owner_fence == 0 {
            return Err(RelayCommandError::MissingOwnerFence);
        }
        Ok(Decision::event(RelayInvocationEvent::Claimed(Claimed {
            tenant: command.key.tenant().to_owned(),
            grant_project: command.key.grant_project().to_owned(),
            grant: command.key.grant().to_owned(),
            invocation: command.key.invocation().to_owned(),
            binding_id: command.binding_id.clone(),
            owner_fence: command.owner_fence,
            restore_epoch: command.restore_epoch,
            max_acknowledged_expiry: command.max_acknowledged_expiry,
        })))
    }
}

#[derive(Clone, Debug)]
pub struct RecordAcceptance {
    key: RelayInvocationKey,
    pub owner_fence: u64,
    pub restore_epoch: u64,
    acknowledgement: AcceptanceAcknowledgement,
    stream_id: String,
}

impl RecordAcceptance {
    pub fn new(key: RelayInvocationKey, owner_fence: u64, acknowledgement: AcceptanceAcknowledgement) -> Self {
        let stream_id = key.stream_id();
        Self {
            key,
            owner_fence,
            restore_epoch: 0,
            acknowledgement,
            stream_id,
        }
    }

    #[must_use]
    pub const fn with_restore_epoch(mut self, restore_epoch: u64) -> Self {
        self.restore_epoch = restore_epoch;
        self
    }
}

impl RecordAcceptance {
    pub const fn key(&self) -> &RelayInvocationKey {
        &self.key
    }

    pub const fn acknowledgement(&self) -> &AcceptanceAcknowledgement {
        &self.acknowledgement
    }
}

impl Decider for RecordAcceptance {
    type StreamId = str;
    type State = RelayInvocationState;
    type Event = RelayInvocationEvent;
    type DecideError = RelayCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.phase() != RelayPhase::Claimed {
            return Err(RelayCommandError::InvalidPhase);
        }
        if command.owner_fence == 0 {
            return Err(RelayCommandError::MissingOwnerFence);
        }
        if state.restore_epoch() != command.restore_epoch {
            return Err(RelayCommandError::RestoreEpochMismatch);
        }
        if state.owner_fence() != command.owner_fence {
            return Err(RelayCommandError::OwnerFenceMismatch);
        }
        if command.key.invocation() != command.acknowledgement.invocation_id().value {
            return Err(RelayCommandError::InvalidAcceptance);
        }
        Ok(Decision::event(RelayInvocationEvent::AcceptanceRecorded(
            AcceptanceRecorded {
                event_id: command.key.audit_event_id(RelayAuditEvent::Acceptance),
                acknowledged_event_id: command.acknowledgement.event_id().to_owned(),
                stream: command.acknowledgement.stream().to_owned(),
                sequence: command.acknowledgement.sequence(),
                invocation_id: command.acknowledgement.invocation_id().value.clone(),
                correlation_id: command.acknowledgement.correlation_id().value.clone(),
                owner_fence: command.owner_fence,
                restore_epoch: command.restore_epoch,
            },
        )))
    }
}

#[derive(Clone, Debug)]
pub struct RecordSendIntent {
    key: RelayInvocationKey,
    pub owner_fence: u64,
    pub restore_epoch: u64,
    stream_id: String,
}

impl RecordSendIntent {
    pub fn new(key: RelayInvocationKey, owner_fence: u64) -> Self {
        let stream_id = key.stream_id();
        Self {
            key,
            owner_fence,
            restore_epoch: 0,
            stream_id,
        }
    }

    #[must_use]
    pub const fn with_restore_epoch(mut self, restore_epoch: u64) -> Self {
        self.restore_epoch = restore_epoch;
        self
    }
}

impl RecordSendIntent {
    pub const fn key(&self) -> &RelayInvocationKey {
        &self.key
    }
}

impl Decider for RecordSendIntent {
    type StreamId = str;
    type State = RelayInvocationState;
    type Event = RelayInvocationEvent;
    type DecideError = RelayCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.phase() != RelayPhase::Audited {
            return Err(RelayCommandError::InvalidPhase);
        }
        if command.owner_fence == 0 {
            return Err(RelayCommandError::MissingOwnerFence);
        }
        if state.restore_epoch() != command.restore_epoch {
            return Err(RelayCommandError::RestoreEpochMismatch);
        }
        if state.owner_fence() != command.owner_fence {
            return Err(RelayCommandError::OwnerFenceMismatch);
        }
        Ok(Decision::event(RelayInvocationEvent::SendIntent(SendIntent {
            owner_fence: command.owner_fence,
            restore_epoch: command.restore_epoch,
        })))
    }
}

#[derive(Clone, Debug)]
pub struct FenceOwner {
    key: RelayInvocationKey,
    pub owner_fence: u64,
    pub restore_epoch: u64,
    stream_id: String,
}

impl FenceOwner {
    pub fn new(key: RelayInvocationKey, owner_fence: u64) -> Self {
        let stream_id = key.stream_id();
        Self {
            key,
            owner_fence,
            restore_epoch: 0,
            stream_id,
        }
    }

    #[must_use]
    pub const fn with_restore_epoch(mut self, restore_epoch: u64) -> Self {
        self.restore_epoch = restore_epoch;
        self
    }
}

impl FenceOwner {
    pub const fn key(&self) -> &RelayInvocationKey {
        &self.key
    }
}

impl Decider for FenceOwner {
    type StreamId = str;
    type State = RelayInvocationState;
    type Event = RelayInvocationEvent;
    type DecideError = RelayCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if !matches!(
            state.phase(),
            RelayPhase::Claimed | RelayPhase::Audited | RelayPhase::SendIntent
        ) {
            return Err(RelayCommandError::InvalidPhase);
        }
        if command.owner_fence == 0 {
            return Err(RelayCommandError::MissingOwnerFence);
        }
        if state.restore_epoch() != command.restore_epoch {
            return Err(RelayCommandError::RestoreEpochMismatch);
        }
        if command.owner_fence <= state.owner_fence() {
            return Err(RelayCommandError::OwnerFenceMismatch);
        }
        Ok(Decision::event(RelayInvocationEvent::OwnerFenced(OwnerFenced {
            owner_fence: command.owner_fence,
            restore_epoch: command.restore_epoch,
        })))
    }
}

#[derive(Clone, Debug)]
pub struct RecordTerminal {
    key: RelayInvocationKey,
    pub owner_fence: u64,
    pub restore_epoch: u64,
    pub outcome: TerminalOutcome,
    stream_id: String,
}

impl RecordTerminal {
    pub fn new(key: RelayInvocationKey, owner_fence: u64, outcome: TerminalOutcome) -> Self {
        let stream_id = key.stream_id();
        Self {
            key,
            owner_fence,
            restore_epoch: 0,
            outcome,
            stream_id,
        }
    }

    #[must_use]
    pub const fn with_restore_epoch(mut self, restore_epoch: u64) -> Self {
        self.restore_epoch = restore_epoch;
        self
    }
}

impl RecordTerminal {
    pub const fn key(&self) -> &RelayInvocationKey {
        &self.key
    }
}

impl Decider for RecordTerminal {
    type StreamId = str;
    type State = RelayInvocationState;
    type Event = RelayInvocationEvent;
    type DecideError = RelayCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.owner_fence == 0 {
            return Err(RelayCommandError::MissingOwnerFence);
        }
        if state.restore_epoch() != command.restore_epoch {
            return Err(RelayCommandError::RestoreEpochMismatch);
        }
        if state.owner_fence() != command.owner_fence {
            return Err(RelayCommandError::OwnerFenceMismatch);
        }
        let event_id = command.key.audit_event_id(RelayAuditEvent::Completion);
        let terminal = match (&command.outcome, state.phase()) {
            (TerminalOutcome::Completed { result, response_bytes }, RelayPhase::SendIntent) => {
                if result.is_empty() {
                    return Err(RelayCommandError::MissingResult);
                }
                Terminal::Completed {
                    event_id,
                    owner_fence: command.owner_fence,
                    restore_epoch: command.restore_epoch,
                    result: result.clone(),
                    response_bytes: *response_bytes,
                }
            }
            (TerminalOutcome::NotSent { reason }, RelayPhase::Claimed | RelayPhase::Audited) => {
                if reason.is_empty() {
                    return Err(RelayCommandError::MissingResult);
                }
                Terminal::NotSent {
                    event_id,
                    owner_fence: command.owner_fence,
                    restore_epoch: command.restore_epoch,
                    reason: reason.clone(),
                }
            }
            (TerminalOutcome::OutcomeUnknown { reason }, RelayPhase::SendIntent) => {
                if reason.is_empty() {
                    return Err(RelayCommandError::MissingResult);
                }
                Terminal::OutcomeUnknown {
                    event_id,
                    owner_fence: command.owner_fence,
                    restore_epoch: command.restore_epoch,
                    reason: reason.clone(),
                }
            }
            _ => return Err(RelayCommandError::InvalidPhase),
        };
        Ok(Decision::event(RelayInvocationEvent::Terminal(terminal)))
    }
}
