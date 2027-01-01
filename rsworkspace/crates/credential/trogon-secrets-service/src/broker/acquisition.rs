//! The Acquisition decider.
//!
//! One Acquisition follows one admitted invocation through the custody call
//! and the original reply. The state is a pure fold of the broker event
//! stream; replay never acquires material or grants publication rights.

use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogonai_credential_broker_proto::state::v1alpha1::{
    SuccessfulAcquisition, acquisition::Phase, successful_acquisition::Reply,
};
use trogonai_credential_broker_proto::v1alpha1::AcquisitionFailureReason;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquiredAccessMetadata, AcquisitionAcceptance, AcquisitionAccepted, AcquisitionDispatched, AcquisitionEvidence,
    AcquisitionFailed, AcquisitionFailure, AcquisitionFailureRecord, AcquisitionOutcomeUnknown, AcquisitionRef,
    AcquisitionReplyOutcomeUnknown, AcquisitionReplyPublished, AcquisitionReplyReserved, AcquisitionReplyStatus,
    AcquisitionReplyWithheld, AcquisitionStatus, AcquisitionSucceeded, CompletedAcquisition, ModelAcquisitionAccepted,
    ReplyWithholdingReason, acquisition_event, acquisition_failure_record, acquisition_reply_status,
    acquisition_status,
};

use super::codec::AcquisitionEvent;
use super::ports::acquisition_failure;

pub(super) async fn read_acquisition<S: StreamRead<str>>(
    store: &S,
    stream_id: &str,
) -> Result<Option<AcquisitionState>, AcquisitionFailure> {
    let response = store
        .read_stream(ReadStreamRequest {
            stream_id,
            from: ReadFrom::Beginning,
        })
        .await
        .map_err(|_| acquisition_failure(AcquisitionFailureReason::Internal))?;
    let invalid_event = || acquisition_failure(AcquisitionFailureReason::IntegrityFailure);
    let mut state = AcquisitionState::default();
    for event in response.events {
        let Some(event) = event.decode::<AcquisitionEvent>().map_err(|_| invalid_event())? else {
            return Err(invalid_event());
        };
        state = state.evolve(&event).map_err(|_| invalid_event())?;
    }
    Ok(state.present().is_some().then_some(state))
}

/// Both accepted event types fold into the same phase machine. This
/// in-memory state is rebuilt from events, never used as a wire snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct Acquisition {
    pub acquisition_ref: MessageField<AcquisitionRef>,
    pub acceptance: MessageField<AcquisitionEvidence>,
    pub phase: Option<Phase>,
}

/// The folded state of one acquisition stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum AcquisitionState {
    /// No `AcquisitionAccepted` has been observed.
    #[default]
    Missing,
    /// The accepted acquisition and its current phase.
    Present(Box<Acquisition>),
}

impl AcquisitionState {
    /// Returns the accepted acquisition, if the stream has one.
    pub fn present(&self) -> Option<&Acquisition> {
        match self {
            Self::Missing => None,
            Self::Present(acquisition) => Some(acquisition.as_ref()),
        }
    }

    /// Returns the accepted acquisition's reference, if the stream has one.
    pub fn acquisition_ref(&self) -> Option<&AcquisitionRef> {
        self.present()?.acquisition_ref.as_option()
    }

    /// Builds the metadata-only status for an authorized reader.
    pub fn status(&self) -> Option<AcquisitionStatus> {
        let acquisition = self.present()?;
        let acquisition_ref = acquisition.acquisition_ref.as_option()?.clone();
        let custody = match acquisition.phase.as_ref()? {
            Phase::Accepted(_) => acquisition_status::Custody::Pending(
                trogonai_credential_broker_proto::v1alpha1::AcquisitionPendingStage::ACQUISITION_PENDING_STAGE_ACCEPTED.into(),
            ),
            Phase::Dispatched(_) => acquisition_status::Custody::Pending(
                trogonai_credential_broker_proto::v1alpha1::AcquisitionPendingStage::ACQUISITION_PENDING_STAGE_CUSTODY_PENDING.into(),
            ),
            Phase::OutcomeUnknown(_) => acquisition_status::Custody::Pending(
                trogonai_credential_broker_proto::v1alpha1::AcquisitionPendingStage::ACQUISITION_PENDING_STAGE_CUSTODY_OUTCOME_UNKNOWN.into(),
            ),
            Phase::Succeeded(success) => acquisition_status::Custody::Succeeded(Box::new(
                CompletedAcquisition {
                    access_metadata: success.access_metadata.clone(),
                    reply: MessageField::some(reply_status(success.reply.as_ref())),
                },
            )),
            Phase::Failed(failure) => {
                acquisition_status::Custody::Failed(Box::new(failure_from_record(failure)?))
            }
        };
        Some(AcquisitionStatus {
            acquisition_ref: MessageField::some(acquisition_ref),
            custody: Some(custody),
        })
    }
}

fn reply_status(reply: Option<&Reply>) -> AcquisitionReplyStatus {
    let publication = match reply {
        Some(Reply::AwaitingReply(_)) | None => acquisition_reply_status::Publication::AwaitingReply(Box::default()),
        Some(Reply::ReplyReserved(_)) => acquisition_reply_status::Publication::Reserved(Box::default()),
        Some(Reply::ReplyPublished(_)) => acquisition_reply_status::Publication::Published(Box::default()),
        Some(Reply::ReplyWithheld(reason)) => acquisition_reply_status::Publication::Withheld(*reason),
        Some(Reply::ReplyOutcomeUnknown(_)) => acquisition_reply_status::Publication::OutcomeUnknown(Box::default()),
    };
    AcquisitionReplyStatus {
        publication: Some(publication),
    }
}

fn failure_from_record(record: &AcquisitionFailureRecord) -> Option<AcquisitionFailure> {
    match record.origin.as_ref()? {
        acquisition_failure_record::Origin::BeforeDispatch(failure) => Some((**failure).clone()),
        acquisition_failure_record::Origin::Custody(failure) => failure.failure.as_option().cloned(),
        acquisition_failure_record::Origin::DispatchAborted(aborted) => aborted.failure.as_option().cloned(),
    }
}

/// Why an event cannot be folded into an acquisition stream.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AcquisitionEvolveError {
    #[error("the acquisition stream has no accepted genesis event")]
    MissingGenesis,
    #[error("an accepted genesis event appeared after the stream started")]
    UnexpectedGenesis,
    #[error("the event names a different acquisition")]
    ScopeMismatch,
    #[error("the event is not valid in the current acquisition phase")]
    InvalidTransition,
    #[error("the event payload is missing")]
    MissingEvent,
    #[error("the event is missing a required field")]
    MissingField,
    #[error("the accepted event does not match its acquisition reference")]
    AcceptanceScopeMismatch,
}

/// The final disposition of one acquisition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrokerAcquisitionTerminalReason {
    /// Access acquisition failed.
    Failed,
    /// The acquired access reply was published.
    ReplyPublished,
    /// The reply was withheld.
    ReplyWithheld,
    /// The reply's publication could not be confirmed.
    ReplyOutcomeUnknown,
}

impl Terminal for AcquisitionState {
    type Reason = BrokerAcquisitionTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        match state.present()?.phase.as_ref()? {
            Phase::Failed(_) => Some(BrokerAcquisitionTerminalReason::Failed),
            Phase::Succeeded(success) => match success.reply.as_ref()? {
                Reply::ReplyPublished(_) => Some(BrokerAcquisitionTerminalReason::ReplyPublished),
                Reply::ReplyWithheld(_) => Some(BrokerAcquisitionTerminalReason::ReplyWithheld),
                Reply::ReplyOutcomeUnknown(_) => Some(BrokerAcquisitionTerminalReason::ReplyOutcomeUnknown),
                Reply::AwaitingReply(_) | Reply::ReplyReserved(_) => None,
            },
            Phase::Accepted(_) | Phase::Dispatched(_) | Phase::OutcomeUnknown(_) => None,
        }
    }
}

impl Evolve<AcquisitionEvent> for AcquisitionState {
    type Error = AcquisitionEvolveError;

    fn evolve(self, event: &AcquisitionEvent) -> Result<Self, Self::Error> {
        let event = event.0.event.as_ref().ok_or(AcquisitionEvolveError::MissingEvent)?;
        match self {
            Self::Missing => match event {
                acquisition_event::Event::Accepted(accepted) => {
                    let session = accepted
                        .acceptance
                        .as_option()
                        .ok_or(AcquisitionEvolveError::MissingField)?;
                    accept(accepted.acquisition_ref.as_option(), session_evidence(session))
                }
                acquisition_event::Event::ModelAccepted(accepted) => {
                    let evidence = accepted
                        .acceptance
                        .as_option()
                        .ok_or(AcquisitionEvolveError::MissingField)?;
                    if evidence.workload_use.is_unset() || evidence.granted_use.is_set() {
                        return Err(AcquisitionEvolveError::AcceptanceScopeMismatch);
                    }
                    accept(accepted.acquisition_ref.as_option(), evidence.clone())
                }
                _ => Err(AcquisitionEvolveError::MissingGenesis),
            },
            Self::Present(mut acquisition) => {
                let expected = acquisition
                    .acquisition_ref
                    .as_option()
                    .ok_or(AcquisitionEvolveError::MissingField)?;
                let actual = event_ref(event).ok_or(AcquisitionEvolveError::MissingField)?;
                if expected != actual {
                    return Err(AcquisitionEvolveError::ScopeMismatch);
                }
                let phase = acquisition.phase.take().ok_or(AcquisitionEvolveError::MissingField)?;
                acquisition.phase = Some(evolve_phase(phase, event)?);
                Ok(Self::Present(acquisition))
            }
        }
    }
}

fn session_evidence(session: &AcquisitionAcceptance) -> AcquisitionEvidence {
    AcquisitionEvidence {
        r#use: session.r#use.clone(),
        granted_use: session.granted_use.clone(),
        delegated_use: session.delegated_use.clone(),
        connection_ref: session.connection_ref.clone(),
        authorization_generation: session.authorization_generation,
        credential_role: session.credential_role.clone(),
        destination: session.destination.clone(),
        method: session.method.clone(),
        recipient: session.recipient.clone(),
        correlation_id: session.correlation_id.clone(),
        invocation_id: session.invocation_id.clone(),
        request_digest: session.request_digest.clone(),
        deadline: session.deadline.clone(),
        purpose: session.purpose.clone(),
        permit_ref: session.permit_ref.clone(),
        egress_policy_ref: session.egress_policy_ref.clone(),
        workload_use: MessageField::none(),
    }
}

fn session_acceptance(evidence: AcquisitionEvidence) -> AcquisitionAcceptance {
    AcquisitionAcceptance {
        r#use: evidence.r#use,
        granted_use: evidence.granted_use,
        delegated_use: evidence.delegated_use,
        connection_ref: evidence.connection_ref,
        authorization_generation: evidence.authorization_generation,
        credential_role: evidence.credential_role,
        destination: evidence.destination,
        method: evidence.method,
        recipient: evidence.recipient,
        correlation_id: evidence.correlation_id,
        invocation_id: evidence.invocation_id,
        request_digest: evidence.request_digest,
        deadline: evidence.deadline,
        purpose: evidence.purpose,
        permit_ref: evidence.permit_ref,
        egress_policy_ref: evidence.egress_policy_ref,
    }
}

fn require_acceptance(
    acquisition_ref: &AcquisitionRef,
    acceptance: &AcquisitionEvidence,
) -> Result<(), AcquisitionEvolveError> {
    if acquisition_ref.tenant_id.as_option().is_none()
        || acquisition_ref.resource_parent.as_option().is_none()
        || acquisition_ref
            .acquisition_id
            .as_option()
            .is_none_or(|id| id.sha256.len() != 32)
    {
        return Err(AcquisitionEvolveError::MissingField);
    }
    if acceptance.r#use.as_option().is_none()
        || acceptance.invocation_id.as_option().is_none()
        || acceptance.correlation_id.as_option().is_none()
        || acceptance.request_digest.as_option().is_none()
        || acceptance
            .purpose
            .as_option()
            .is_none_or(|purpose| purpose.purpose.is_none())
    {
        return Err(AcquisitionEvolveError::MissingField);
    }
    let use_grant = match acceptance
        .r#use
        .as_option()
        .and_then(|use_ref| use_ref.binding.as_ref())
        .ok_or(AcquisitionEvolveError::MissingField)?
    {
        trogonai_credential_broker_proto::v1alpha1::connector_credential_use::Binding::HttpProxy(binding) => {
            binding.grant_ref.as_option()
        }
        trogonai_credential_broker_proto::v1alpha1::connector_credential_use::Binding::McpSession(binding) => {
            binding.grant_ref.as_option()
        }
    };
    let granted_grant = super::admission::accepted_grant(acceptance, acquisition_ref.tenant_id.as_option())
        .ok_or(AcquisitionEvolveError::MissingField)?;
    if use_grant != Some(granted_grant) {
        return Err(AcquisitionEvolveError::AcceptanceScopeMismatch);
    }
    let grant_parent = granted_grant
        .resource_parent
        .as_option()
        .ok_or(AcquisitionEvolveError::MissingField)?;
    if acquisition_ref.resource_parent.as_option() != Some(grant_parent) {
        return Err(AcquisitionEvolveError::AcceptanceScopeMismatch);
    }
    if let Some(trogonai_credential_broker_proto::v1alpha1::acquisition_purpose::Purpose::Replacement(replacement)) =
        acceptance
            .purpose
            .as_option()
            .and_then(|purpose| purpose.purpose.as_ref())
    {
        let original = replacement
            .original_acquisition_ref
            .as_option()
            .ok_or(AcquisitionEvolveError::MissingField)?;
        if original.tenant_id.as_option() != acquisition_ref.tenant_id.as_option()
            || original.resource_parent.as_option() != acquisition_ref.resource_parent.as_option()
            || original.acquisition_id.as_option() == acquisition_ref.acquisition_id.as_option()
        {
            return Err(AcquisitionEvolveError::AcceptanceScopeMismatch);
        }
    }
    Ok(())
}

fn accept(
    acquisition_ref: Option<&AcquisitionRef>,
    acceptance: AcquisitionEvidence,
) -> Result<AcquisitionState, AcquisitionEvolveError> {
    let acquisition_ref = acquisition_ref.ok_or(AcquisitionEvolveError::MissingField)?;
    require_acceptance(acquisition_ref, &acceptance)?;
    Ok(AcquisitionState::Present(Box::new(Acquisition {
        acquisition_ref: MessageField::some(acquisition_ref.clone()),
        acceptance: MessageField::some(acceptance),
        phase: Some(Phase::Accepted(Box::default())),
    })))
}

fn event_ref(event: &acquisition_event::Event) -> Option<&AcquisitionRef> {
    match event {
        acquisition_event::Event::Accepted(event) => event.acquisition_ref.as_option(),
        acquisition_event::Event::ModelAccepted(event) => event.acquisition_ref.as_option(),
        acquisition_event::Event::Dispatched(event) => event.acquisition_ref.as_option(),
        acquisition_event::Event::OutcomeUnknown(event) => event.acquisition_ref.as_option(),
        acquisition_event::Event::Succeeded(event) => event.acquisition_ref.as_option(),
        acquisition_event::Event::Failed(event) => event.acquisition_ref.as_option(),
        acquisition_event::Event::ReplyReserved(event) => event.acquisition_ref.as_option(),
        acquisition_event::Event::ReplyPublished(event) => event.acquisition_ref.as_option(),
        acquisition_event::Event::ReplyWithheld(event) => event.acquisition_ref.as_option(),
        acquisition_event::Event::ReplyOutcomeUnknown(event) => event.acquisition_ref.as_option(),
    }
}

fn evolve_phase(phase: Phase, event: &acquisition_event::Event) -> Result<Phase, AcquisitionEvolveError> {
    match (phase, event) {
        (Phase::Accepted(_), acquisition_event::Event::Dispatched(event)) => {
            let operation = required_operation(&event.credential_operation_id)?;
            Ok(Phase::Dispatched(Box::new(operation)))
        }
        (Phase::Accepted(_), acquisition_event::Event::Failed(event)) => {
            let failure = required_failure(event)?;
            match failure.origin.as_ref() {
                Some(acquisition_failure_record::Origin::BeforeDispatch(_)) => Ok(Phase::Failed(Box::new(failure))),
                _ => Err(AcquisitionEvolveError::InvalidTransition),
            }
        }
        (Phase::Dispatched(operation), acquisition_event::Event::OutcomeUnknown(event)) => {
            require_same_operation(&operation, &event.credential_operation_id)?;
            Ok(Phase::OutcomeUnknown(operation))
        }
        (Phase::Dispatched(operation), acquisition_event::Event::Succeeded(event)) => succeed(*operation, event),
        (Phase::Dispatched(operation), acquisition_event::Event::Failed(event)) => {
            let failure = required_failure(event)?;
            match failure.origin.as_ref() {
                Some(acquisition_failure_record::Origin::Custody(custody)) => {
                    require_same_operation(&operation, &custody.credential_operation_id)?;
                    Ok(Phase::Failed(Box::new(failure)))
                }
                Some(acquisition_failure_record::Origin::DispatchAborted(aborted)) => {
                    require_same_operation(&operation, &aborted.credential_operation_id)?;
                    Ok(Phase::Failed(Box::new(failure)))
                }
                _ => Err(AcquisitionEvolveError::InvalidTransition),
            }
        }
        (Phase::OutcomeUnknown(operation), acquisition_event::Event::Succeeded(event)) => succeed(*operation, event),
        (Phase::OutcomeUnknown(operation), acquisition_event::Event::Failed(event)) => {
            let failure = required_failure(event)?;
            match failure.origin.as_ref() {
                Some(acquisition_failure_record::Origin::Custody(custody)) => {
                    require_same_operation(&operation, &custody.credential_operation_id)?;
                    Ok(Phase::Failed(Box::new(failure)))
                }
                _ => Err(AcquisitionEvolveError::InvalidTransition),
            }
        }
        (Phase::Succeeded(mut success), acquisition_event::Event::ReplyReserved(_)) => match success.reply.as_ref() {
            Some(Reply::AwaitingReply(_)) => {
                success.reply = Some(Reply::ReplyReserved(Box::default()));
                Ok(Phase::Succeeded(success))
            }
            _ => Err(AcquisitionEvolveError::InvalidTransition),
        },
        (Phase::Succeeded(mut success), acquisition_event::Event::ReplyPublished(_)) => match success.reply.as_ref() {
            Some(Reply::ReplyReserved(_)) => {
                success.reply = Some(Reply::ReplyPublished(Box::default()));
                Ok(Phase::Succeeded(success))
            }
            _ => Err(AcquisitionEvolveError::InvalidTransition),
        },
        (Phase::Succeeded(mut success), acquisition_event::Event::ReplyWithheld(event)) => {
            if !matches!(
                success.reply.as_ref(),
                Some(Reply::AwaitingReply(_) | Reply::ReplyReserved(_))
            ) {
                return Err(AcquisitionEvolveError::InvalidTransition);
            }
            let reason = event
                .reason
                .as_known()
                .filter(|reason| *reason != ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_UNSPECIFIED)
                .ok_or(AcquisitionEvolveError::MissingField)?;
            success.reply = Some(Reply::ReplyWithheld(reason.into()));
            Ok(Phase::Succeeded(success))
        }
        (Phase::Succeeded(mut success), acquisition_event::Event::ReplyOutcomeUnknown(_)) => {
            match success.reply.as_ref() {
                Some(Reply::ReplyReserved(_)) => {
                    success.reply = Some(Reply::ReplyOutcomeUnknown(Box::default()));
                    Ok(Phase::Succeeded(success))
                }
                _ => Err(AcquisitionEvolveError::InvalidTransition),
            }
        }
        _ => Err(AcquisitionEvolveError::InvalidTransition),
    }
}

fn required_operation(
    operation: &MessageField<
        trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialOperationId,
        buffa::Inline<trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialOperationId>,
    >,
) -> Result<
    trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialOperationId,
    AcquisitionEvolveError,
> {
    operation
        .as_option()
        .cloned()
        .ok_or(AcquisitionEvolveError::MissingField)
}

fn require_same_operation(
    expected: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialOperationId,
    actual: &MessageField<
        trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialOperationId,
        buffa::Inline<trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialOperationId>,
    >,
) -> Result<(), AcquisitionEvolveError> {
    if actual.as_option() == Some(expected) {
        Ok(())
    } else {
        Err(AcquisitionEvolveError::ScopeMismatch)
    }
}

fn required_failure(event: &AcquisitionFailed) -> Result<AcquisitionFailureRecord, AcquisitionEvolveError> {
    event
        .failure
        .as_option()
        .cloned()
        .ok_or(AcquisitionEvolveError::MissingField)
}

fn succeed(
    operation: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialOperationId,
    event: &AcquisitionSucceeded,
) -> Result<Phase, AcquisitionEvolveError> {
    require_same_operation(&operation, &event.credential_operation_id)?;
    let metadata = event
        .access_metadata
        .as_option()
        .cloned()
        .ok_or(AcquisitionEvolveError::MissingField)?;
    Ok(Phase::Succeeded(Box::new(SuccessfulAcquisition {
        credential_operation_id: MessageField::some(operation),
        access_metadata: MessageField::some(metadata),
        reply: Some(Reply::AwaitingReply(Box::default())),
    })))
}

/// Why an acquisition command cannot be decided.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AcquisitionCommandError {
    #[error("the acquisition already exists")]
    AlreadyExists,
    #[error("the acquisition does not exist")]
    Missing,
    #[error("the acquisition is not in a phase that accepts this command")]
    WrongPhase,
    #[error("the command is missing a required field")]
    MissingField,
    #[error("the command names a different acquisition")]
    ScopeMismatch,
}

fn present(state: &AcquisitionState) -> Result<&Acquisition, AcquisitionCommandError> {
    state.present().ok_or(AcquisitionCommandError::Missing)
}

fn require_ref(state: &AcquisitionState, acquisition_ref: &AcquisitionRef) -> Result<(), AcquisitionCommandError> {
    if state.acquisition_ref() == Some(acquisition_ref) {
        Ok(())
    } else {
        Err(AcquisitionCommandError::ScopeMismatch)
    }
}

/// Creates the acquisition stream after live admission.
#[derive(Clone, Debug)]
pub struct AcceptAcquisition {
    stream_id: String,
    event: AcquisitionEvent,
}

impl AcceptAcquisition {
    pub fn new(
        stream_id: String,
        acquisition_ref: AcquisitionRef,
        acceptance: AcquisitionEvidence,
    ) -> Result<Self, AcquisitionCommandError> {
        require_acceptance(&acquisition_ref, &acceptance).map_err(|error| match error {
            AcquisitionEvolveError::AcceptanceScopeMismatch => AcquisitionCommandError::ScopeMismatch,
            _ => AcquisitionCommandError::MissingField,
        })?;
        let acquisition_ref = MessageField::some(acquisition_ref);
        let event = if acceptance.workload_use.is_set() {
            acquisition_event::Event::ModelAccepted(Box::new(ModelAcquisitionAccepted {
                acquisition_ref,
                acceptance: MessageField::some(acceptance),
            }))
        } else {
            acquisition_event::Event::Accepted(Box::new(AcquisitionAccepted {
                acquisition_ref,
                acceptance: MessageField::some(session_acceptance(acceptance)),
            }))
        };
        Ok(Self {
            stream_id,
            event: AcquisitionEvent::from_event(event),
        })
    }
}

impl Decider for AcceptAcquisition {
    type StreamId = str;
    type State = AcquisitionState;
    type Event = AcquisitionEvent;
    type DecideError = AcquisitionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(AcquisitionCommandError::AlreadyExists);
        }
        Ok(Decision::event(command.event.clone()))
    }
}

/// Appends the one-time custody dispatch intent.
#[derive(Clone, Debug)]
pub struct RecordDispatch {
    pub stream_id: String,
    pub acquisition_ref: AcquisitionRef,
    pub credential_operation_id:
        trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialOperationId,
}

impl Decider for RecordDispatch {
    type StreamId = str;
    type State = AcquisitionState;
    type Event = AcquisitionEvent;
    type DecideError = AcquisitionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let acquisition = present(state)?;
        require_ref(state, &command.acquisition_ref)?;
        if !matches!(acquisition.phase, Some(Phase::Accepted(_))) {
            return Err(AcquisitionCommandError::WrongPhase);
        }
        Ok(Decision::event(AcquisitionEvent::from_event(
            acquisition_event::Event::Dispatched(Box::new(AcquisitionDispatched {
                acquisition_ref: MessageField::some(command.acquisition_ref.clone()),
                credential_operation_id: MessageField::some(command.credential_operation_id.clone()),
            })),
        )))
    }
}

/// Records that custody settlement is unconfirmed.
#[derive(Clone, Debug)]
pub struct RecordOutcomeUnknown {
    pub stream_id: String,
    pub acquisition_ref: AcquisitionRef,
    pub credential_operation_id:
        trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialOperationId,
}

impl Decider for RecordOutcomeUnknown {
    type StreamId = str;
    type State = AcquisitionState;
    type Event = AcquisitionEvent;
    type DecideError = AcquisitionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let acquisition = present(state)?;
        require_ref(state, &command.acquisition_ref)?;
        match &acquisition.phase {
            Some(Phase::Dispatched(operation)) if operation.as_ref() == &command.credential_operation_id => {}
            _ => return Err(AcquisitionCommandError::WrongPhase),
        }
        Ok(Decision::event(AcquisitionEvent::from_event(
            acquisition_event::Event::OutcomeUnknown(Box::new(AcquisitionOutcomeUnknown {
                acquisition_ref: MessageField::some(command.acquisition_ref.clone()),
                credential_operation_id: MessageField::some(command.credential_operation_id.clone()),
            })),
        )))
    }
}

/// Records custody success and its safe access metadata.
#[derive(Clone, Debug)]
pub struct RecordSucceeded {
    pub stream_id: String,
    pub acquisition_ref: AcquisitionRef,
    pub credential_operation_id:
        trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialOperationId,
    pub access_metadata: AcquiredAccessMetadata,
}

impl Decider for RecordSucceeded {
    type StreamId = str;
    type State = AcquisitionState;
    type Event = AcquisitionEvent;
    type DecideError = AcquisitionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let acquisition = present(state)?;
        require_ref(state, &command.acquisition_ref)?;
        match &acquisition.phase {
            Some(Phase::Dispatched(operation) | Phase::OutcomeUnknown(operation))
                if operation.as_ref() == &command.credential_operation_id => {}
            _ => return Err(AcquisitionCommandError::WrongPhase),
        }
        Ok(Decision::event(AcquisitionEvent::from_event(
            acquisition_event::Event::Succeeded(Box::new(AcquisitionSucceeded {
                acquisition_ref: MessageField::some(command.acquisition_ref.clone()),
                credential_operation_id: MessageField::some(command.credential_operation_id.clone()),
                access_metadata: MessageField::some(command.access_metadata.clone()),
            })),
        )))
    }
}

/// Records a definitive acquisition failure.
#[derive(Clone, Debug)]
pub struct RecordFailed {
    pub stream_id: String,
    pub acquisition_ref: AcquisitionRef,
    pub origin: acquisition_failure_record::Origin,
}

impl Decider for RecordFailed {
    type StreamId = str;
    type State = AcquisitionState;
    type Event = AcquisitionEvent;
    type DecideError = AcquisitionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let acquisition = present(state)?;
        require_ref(state, &command.acquisition_ref)?;
        let valid = match (&acquisition.phase, &command.origin) {
            (Some(Phase::Accepted(_)), acquisition_failure_record::Origin::BeforeDispatch(_)) => true,
            (Some(Phase::Dispatched(operation)), acquisition_failure_record::Origin::Custody(custody))
            | (Some(Phase::OutcomeUnknown(operation)), acquisition_failure_record::Origin::Custody(custody)) => {
                custody.credential_operation_id.as_option() == Some(operation.as_ref())
            }
            (Some(Phase::Dispatched(operation)), acquisition_failure_record::Origin::DispatchAborted(aborted)) => {
                aborted.credential_operation_id.as_option() == Some(operation.as_ref())
            }
            _ => false,
        };
        if !valid {
            return Err(AcquisitionCommandError::WrongPhase);
        }
        Ok(Decision::event(AcquisitionEvent::from_event(
            acquisition_event::Event::Failed(Box::new(AcquisitionFailed {
                acquisition_ref: MessageField::some(command.acquisition_ref.clone()),
                failure: MessageField::some(AcquisitionFailureRecord {
                    origin: Some(command.origin.clone()),
                }),
            })),
        )))
    }
}

/// Claims the one publication right for the original live request.
#[derive(Clone, Debug)]
pub struct ReserveReply {
    pub stream_id: String,
    pub acquisition_ref: AcquisitionRef,
}

impl Decider for ReserveReply {
    type StreamId = str;
    type State = AcquisitionState;
    type Event = AcquisitionEvent;
    type DecideError = AcquisitionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let acquisition = present(state)?;
        require_ref(state, &command.acquisition_ref)?;
        match &acquisition.phase {
            Some(Phase::Succeeded(success)) if matches!(success.reply, Some(Reply::AwaitingReply(_))) => {}
            _ => return Err(AcquisitionCommandError::WrongPhase),
        }
        Ok(Decision::event(AcquisitionEvent::from_event(
            acquisition_event::Event::ReplyReserved(Box::new(AcquisitionReplyReserved {
                acquisition_ref: MessageField::some(command.acquisition_ref.clone()),
            })),
        )))
    }
}

/// Records observed transport publication.
#[derive(Clone, Debug)]
pub struct RecordReplyPublished {
    pub stream_id: String,
    pub acquisition_ref: AcquisitionRef,
}

impl Decider for RecordReplyPublished {
    type StreamId = str;
    type State = AcquisitionState;
    type Event = AcquisitionEvent;
    type DecideError = AcquisitionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let acquisition = present(state)?;
        require_ref(state, &command.acquisition_ref)?;
        match &acquisition.phase {
            Some(Phase::Succeeded(success)) if matches!(success.reply, Some(Reply::ReplyReserved(_))) => {}
            _ => return Err(AcquisitionCommandError::WrongPhase),
        }
        Ok(Decision::event(AcquisitionEvent::from_event(
            acquisition_event::Event::ReplyPublished(Box::new(AcquisitionReplyPublished {
                acquisition_ref: MessageField::some(command.acquisition_ref.clone()),
            })),
        )))
    }
}

/// Records definitive evidence that no reply was sent.
#[derive(Clone, Debug)]
pub struct RecordReplyWithheld {
    stream_id: String,
    acquisition_ref: AcquisitionRef,
    reason: ReplyWithholdingReason,
}

impl RecordReplyWithheld {
    pub fn new(
        stream_id: String,
        acquisition_ref: AcquisitionRef,
        reason: ReplyWithholdingReason,
    ) -> Result<Self, AcquisitionCommandError> {
        if reason == ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_UNSPECIFIED {
            return Err(AcquisitionCommandError::MissingField);
        }
        Ok(Self {
            stream_id,
            acquisition_ref,
            reason,
        })
    }
}

impl Decider for RecordReplyWithheld {
    type StreamId = str;
    type State = AcquisitionState;
    type Event = AcquisitionEvent;
    type DecideError = AcquisitionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let acquisition = present(state)?;
        require_ref(state, &command.acquisition_ref)?;
        if !matches!(&acquisition.phase, Some(Phase::Succeeded(success)) if success.reply.is_some()) {
            return Err(AcquisitionCommandError::WrongPhase);
        }
        Ok(Decision::event(AcquisitionEvent::from_event(
            acquisition_event::Event::ReplyWithheld(Box::new(AcquisitionReplyWithheld {
                acquisition_ref: MessageField::some(command.acquisition_ref.clone()),
                reason: command.reason.into(),
            })),
        )))
    }
}

/// Records definitive no-send evidence only while no publication is reserved.
///
/// This is the recovery/receipt-only variant. It cannot override a concurrent
/// reservation, unlike [`RecordReplyWithheld`], which the original publisher
/// uses after it holds the reservation.
#[derive(Clone, Debug)]
pub struct WithholdAwaitingReply {
    stream_id: String,
    acquisition_ref: AcquisitionRef,
    reason: ReplyWithholdingReason,
}

impl WithholdAwaitingReply {
    pub fn new(
        stream_id: String,
        acquisition_ref: AcquisitionRef,
        reason: ReplyWithholdingReason,
    ) -> Result<Self, AcquisitionCommandError> {
        if reason == ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_UNSPECIFIED {
            return Err(AcquisitionCommandError::MissingField);
        }
        Ok(Self {
            stream_id,
            acquisition_ref,
            reason,
        })
    }
}

impl Decider for WithholdAwaitingReply {
    type StreamId = str;
    type State = AcquisitionState;
    type Event = AcquisitionEvent;
    type DecideError = AcquisitionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let acquisition = present(state)?;
        require_ref(state, &command.acquisition_ref)?;
        match &acquisition.phase {
            Some(Phase::Succeeded(success)) if matches!(success.reply, Some(Reply::AwaitingReply(_))) => {}
            _ => return Err(AcquisitionCommandError::WrongPhase),
        }
        Ok(Decision::event(AcquisitionEvent::from_event(
            acquisition_event::Event::ReplyWithheld(Box::new(AcquisitionReplyWithheld {
                acquisition_ref: MessageField::some(command.acquisition_ref.clone()),
                reason: command.reason.into(),
            })),
        )))
    }
}

/// Records that a reserved publication can be neither proved nor ruled out.
#[derive(Clone, Debug)]
pub struct RecordReplyOutcomeUnknown {
    pub stream_id: String,
    pub acquisition_ref: AcquisitionRef,
}

impl Decider for RecordReplyOutcomeUnknown {
    type StreamId = str;
    type State = AcquisitionState;
    type Event = AcquisitionEvent;
    type DecideError = AcquisitionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let acquisition = present(state)?;
        require_ref(state, &command.acquisition_ref)?;
        match &acquisition.phase {
            Some(Phase::Succeeded(success)) if matches!(success.reply, Some(Reply::ReplyReserved(_))) => {}
            _ => return Err(AcquisitionCommandError::WrongPhase),
        }
        Ok(Decision::event(AcquisitionEvent::from_event(
            acquisition_event::Event::ReplyOutcomeUnknown(Box::new(AcquisitionReplyOutcomeUnknown {
                acquisition_ref: MessageField::some(command.acquisition_ref.clone()),
            })),
        )))
    }
}
