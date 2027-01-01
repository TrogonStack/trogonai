use std::num::NonZeroU64;

use trogon_decider_runtime::{Active, Decider, Decision, Events, WritePrecondition};
use trogonai_connection_audit_proto::audit::v1alpha1::{ModelInferenceUse, WorkloadUse};

use super::acknowledgement::RelayAuditAcknowledgement;
use super::event::{AcceptanceRecorded, Claimed, OwnerFenced, RelayInvocationEvent, SendIntent, Terminal};
use super::key::{RelayAuditEvent, RelayInvocationKey};
use super::state::{RelayCompletionDetails, RelayInvocationState, RelayPhase};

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
    #[error("provider response evidence requires a completed invocation and any status must be final")]
    InvalidProviderStatus,
    #[error("owner fence does not match the current owner")]
    OwnerFenceMismatch,
    #[error("restore epoch does not match the current authority")]
    RestoreEpochMismatch,
    #[error("command is not valid in the current phase")]
    InvalidPhase,
}

#[derive(Clone, Debug)]
pub struct ClaimInvocation {
    key: RelayInvocationKey,
    binding_id: String,
    owner_fence: NonZeroU64,
    pub restore_epoch: u64,
    pub max_acknowledged_expiry: Option<i64>,
    pub workload: bool,
    stream_id: String,
}

impl ClaimInvocation {
    pub fn new(
        key: RelayInvocationKey,
        binding_id: impl Into<String>,
        owner_fence: u64,
    ) -> Result<Self, RelayCommandError> {
        let binding_id = binding_id.into();
        if binding_id.is_empty() {
            return Err(RelayCommandError::MissingBinding);
        }
        let owner_fence = NonZeroU64::new(owner_fence).ok_or(RelayCommandError::MissingOwnerFence)?;
        let stream_id = key.stream_id();
        Ok(Self {
            key,
            binding_id,
            owner_fence,
            restore_epoch: 0,
            max_acknowledged_expiry: None,
            workload: false,
            stream_id,
        })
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

    #[must_use]
    pub const fn with_workload(mut self, workload: bool) -> Self {
        self.workload = workload;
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.phase() != RelayPhase::Missing {
            return Err(RelayCommandError::InvalidPhase);
        }
        Ok(Decision::event(RelayInvocationEvent::Claimed(Claimed {
            tenant: command.key.tenant().to_owned(),
            grant_project: command.key.grant_project().to_owned(),
            grant: command.key.grant().to_owned(),
            invocation: command.key.invocation().to_owned(),
            binding_id: command.binding_id.clone(),
            owner_fence: command.owner_fence.get(),
            restore_epoch: command.restore_epoch,
            max_acknowledged_expiry: command.max_acknowledged_expiry,
            workload: command.workload,
        })))
    }
}

#[derive(Clone, Debug)]
pub struct RecordAcceptance {
    key: RelayInvocationKey,
    owner_fence: NonZeroU64,
    pub restore_epoch: u64,
    acknowledgement: RelayAuditAcknowledgement,
    input_rejected: bool,
    workload_use: Option<WorkloadUse>,
    model_use: Option<ModelInferenceUse>,
    stream_id: String,
}

impl RecordAcceptance {
    pub fn new(
        key: RelayInvocationKey,
        owner_fence: u64,
        acknowledgement: impl Into<RelayAuditAcknowledgement>,
    ) -> Result<Self, RelayCommandError> {
        let acknowledgement = acknowledgement.into();
        if key.invocation() != acknowledgement.invocation_id().value {
            return Err(RelayCommandError::InvalidAcceptance);
        }
        let owner_fence = NonZeroU64::new(owner_fence).ok_or(RelayCommandError::MissingOwnerFence)?;
        let stream_id = key.stream_id();
        Ok(Self {
            key,
            owner_fence,
            restore_epoch: 0,
            acknowledgement,
            input_rejected: false,
            workload_use: None,
            model_use: None,
            stream_id,
        })
    }

    #[must_use]
    pub const fn with_restore_epoch(mut self, restore_epoch: u64) -> Self {
        self.restore_epoch = restore_epoch;
        self
    }

    /// Records the acceptance receipt and the pre-send rejection in the same append.
    #[must_use]
    pub const fn with_input_rejection(mut self) -> Self {
        self.input_rejected = true;
        self
    }

    pub fn with_model_use(mut self, model_use: ModelInferenceUse) -> Result<Self, RelayCommandError> {
        if self.workload_use.is_some() {
            return Err(RelayCommandError::InvalidAcceptance);
        }
        self.model_use = Some(model_use);
        Ok(self)
    }

    pub fn with_workload_use(mut self, workload_use: WorkloadUse) -> Result<Self, RelayCommandError> {
        if self.model_use.is_some() {
            return Err(RelayCommandError::InvalidAcceptance);
        }
        self.workload_use = Some(workload_use);
        Ok(self)
    }
}

impl RecordAcceptance {
    pub const fn key(&self) -> &RelayInvocationKey {
        &self.key
    }

    pub const fn acknowledgement(&self) -> &RelayAuditAcknowledgement {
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.phase() != RelayPhase::Claimed {
            return Err(RelayCommandError::InvalidPhase);
        }
        if state.restore_epoch() != command.restore_epoch {
            return Err(RelayCommandError::RestoreEpochMismatch);
        }
        if state.owner_fence() != command.owner_fence.get() {
            return Err(RelayCommandError::OwnerFenceMismatch);
        }
        if command.model_use.is_some() && !state.is_workload() {
            return Err(RelayCommandError::InvalidAcceptance);
        }
        let accepted = RelayInvocationEvent::AcceptanceRecorded(Box::new(AcceptanceRecorded {
            event_id: command.key.audit_event_id(RelayAuditEvent::Acceptance),
            acknowledged_event_id: command.acknowledgement.event_id().to_owned(),
            stream: command.acknowledgement.stream().to_owned(),
            sequence: command.acknowledgement.sequence(),
            invocation_id: command.acknowledgement.invocation_id().value.clone(),
            correlation_id: command.acknowledgement.correlation_id().value.clone(),
            owner_fence: command.owner_fence.get(),
            restore_epoch: command.restore_epoch,
            workload_use: command.workload_use.clone(),
            model_use: command.model_use.clone(),
        }));
        if command.input_rejected {
            let rejected = RelayInvocationEvent::Terminal(Terminal::NotSent {
                event_id: command.key.completion_event_id(),
                owner_fence: command.owner_fence.get(),
                restore_epoch: command.restore_epoch,
                reason: "INPUT_REJECTED".to_owned(),
            });
            return Ok(Decision::events(Events::from_first(accepted, vec![rejected])));
        }
        Ok(Decision::event(accepted))
    }
}

#[derive(Clone, Debug)]
pub struct RecordSendIntent {
    key: RelayInvocationKey,
    owner_fence: NonZeroU64,
    pub restore_epoch: u64,
    stream_id: String,
}

impl RecordSendIntent {
    pub fn new(key: RelayInvocationKey, owner_fence: u64) -> Result<Self, RelayCommandError> {
        let owner_fence = NonZeroU64::new(owner_fence).ok_or(RelayCommandError::MissingOwnerFence)?;
        let stream_id = key.stream_id();
        Ok(Self {
            key,
            owner_fence,
            restore_epoch: 0,
            stream_id,
        })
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.phase() != RelayPhase::Audited {
            return Err(RelayCommandError::InvalidPhase);
        }
        if state.restore_epoch() != command.restore_epoch {
            return Err(RelayCommandError::RestoreEpochMismatch);
        }
        if state.owner_fence() != command.owner_fence.get() {
            return Err(RelayCommandError::OwnerFenceMismatch);
        }
        Ok(Decision::event(RelayInvocationEvent::SendIntent(SendIntent {
            owner_fence: command.owner_fence.get(),
            restore_epoch: command.restore_epoch,
        })))
    }
}

#[derive(Clone, Debug)]
pub struct FenceOwner {
    key: RelayInvocationKey,
    owner_fence: NonZeroU64,
    pub restore_epoch: u64,
    stream_id: String,
}

impl FenceOwner {
    pub fn new(key: RelayInvocationKey, owner_fence: u64) -> Result<Self, RelayCommandError> {
        let owner_fence = NonZeroU64::new(owner_fence).ok_or(RelayCommandError::MissingOwnerFence)?;
        let stream_id = key.stream_id();
        Ok(Self {
            key,
            owner_fence,
            restore_epoch: 0,
            stream_id,
        })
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.phase() == RelayPhase::Missing {
            return Err(RelayCommandError::InvalidPhase);
        }
        if state.restore_epoch() != command.restore_epoch {
            return Err(RelayCommandError::RestoreEpochMismatch);
        }
        if command.owner_fence.get() <= state.owner_fence() {
            return Err(RelayCommandError::OwnerFenceMismatch);
        }
        Ok(Decision::event(RelayInvocationEvent::OwnerFenced(OwnerFenced {
            owner_fence: command.owner_fence.get(),
            restore_epoch: command.restore_epoch,
        })))
    }
}

#[derive(Clone, Debug)]
pub struct RecordTerminal {
    key: RelayInvocationKey,
    owner_fence: NonZeroU64,
    pub restore_epoch: u64,
    details: RelayCompletionDetails,
    provider_status: Option<u16>,
    provider_bytes_read: Option<u64>,
    stream_id: String,
}

impl RecordTerminal {
    pub fn new(
        key: RelayInvocationKey,
        owner_fence: u64,
        details: RelayCompletionDetails,
    ) -> Result<Self, RelayCommandError> {
        let result = match &details {
            RelayCompletionDetails::Completed { result, .. } => result,
            RelayCompletionDetails::NotSent { reason } | RelayCompletionDetails::OutcomeUnknown { reason } => reason,
        };
        if result.is_empty() {
            return Err(RelayCommandError::MissingResult);
        }
        let owner_fence = NonZeroU64::new(owner_fence).ok_or(RelayCommandError::MissingOwnerFence)?;
        let stream_id = key.stream_id();
        Ok(Self {
            key,
            owner_fence,
            restore_epoch: 0,
            details,
            provider_status: None,
            provider_bytes_read: None,
            stream_id,
        })
    }

    #[must_use]
    pub const fn with_restore_epoch(mut self, restore_epoch: u64) -> Self {
        self.restore_epoch = restore_epoch;
        self
    }

    pub fn with_provider_status(mut self, status: u16) -> Result<Self, RelayCommandError> {
        if !matches!(self.details, RelayCompletionDetails::Completed { .. }) || !(200..=599).contains(&status) {
            return Err(RelayCommandError::InvalidProviderStatus);
        }
        self.provider_status = Some(status);
        Ok(self)
    }

    pub fn with_provider_bytes_read(mut self, bytes: u64) -> Result<Self, RelayCommandError> {
        if !matches!(self.details, RelayCompletionDetails::Completed { .. }) {
            return Err(RelayCommandError::InvalidProviderStatus);
        }
        self.provider_bytes_read = Some(bytes);
        Ok(self)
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.restore_epoch() != command.restore_epoch {
            return Err(RelayCommandError::RestoreEpochMismatch);
        }
        if state.owner_fence() != command.owner_fence.get() {
            return Err(RelayCommandError::OwnerFenceMismatch);
        }
        let event_id = command.key.audit_event_id(RelayAuditEvent::Completion);
        let terminal = match (&command.details, state.phase()) {
            (RelayCompletionDetails::Completed { result, response_bytes }, RelayPhase::SendIntent) => {
                Terminal::Completed {
                    event_id,
                    owner_fence: command.owner_fence.get(),
                    restore_epoch: command.restore_epoch,
                    result: result.clone(),
                    response_bytes: *response_bytes,
                    provider_status: command.provider_status,
                    provider_bytes_read: command.provider_bytes_read,
                }
            }
            (RelayCompletionDetails::NotSent { reason }, RelayPhase::Claimed | RelayPhase::Audited) => {
                Terminal::NotSent {
                    event_id,
                    owner_fence: command.owner_fence.get(),
                    restore_epoch: command.restore_epoch,
                    reason: reason.clone(),
                }
            }
            (RelayCompletionDetails::OutcomeUnknown { reason }, RelayPhase::SendIntent) => Terminal::OutcomeUnknown {
                event_id,
                owner_fence: command.owner_fence.get(),
                restore_epoch: command.restore_epoch,
                reason: reason.clone(),
            },
            _ => return Err(RelayCommandError::InvalidPhase),
        };
        Ok(Decision::event(RelayInvocationEvent::Terminal(terminal)))
    }
}
