//! Attempt-stream commands. A use is requested once (`NoStream`); a processor
//! claims it before calling a provider (`StreamUnchanged`), so only one instance
//! calls; its outcome is recorded once against the stream (`StreamUnchanged`),
//! so a processor that retries cannot record two outcomes.

use trogon_decider::{Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::agent_vault::v1alpha1;

use super::state::{AttemptState, AttemptStatus};
use crate::constants::COMMAND_SNAPSHOT_CADENCE;
use crate::domain::{
    AttemptId, DispatchId, LeaseId, Money, Origin, ProcessorChargeRef, SessionId, UseFailureReason, UseKind,
    VariableName, Website,
};
use crate::evidence::UseEvidence;

fn attempt_event(
    payload: impl Into<trogonai_proto::agent_vault::VaultUseAttemptEventCase>,
) -> v1alpha1::VaultUseAttemptEvent {
    v1alpha1::VaultUseAttemptEvent {
        event: Some(payload.into()),
    }
}

/// Starts a use attempt against a live grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestVaultItemUse {
    pub attempt_id: AttemptId,
    pub evidence: UseEvidence,
    pub session_id: SessionId,
    /// The amount to charge: required for a card charge, refused otherwise.
    pub charge: Option<Money>,
    /// The origin the agent names for the use: required for a contact fill,
    /// which names no website; for a login it must be the login's own origin;
    /// refused for any other use.
    pub origin: Option<Origin>,
    /// Whether the worker submits the form after a contact fill. Refused for
    /// any other use: a login sign-in always submits, and the rest fill no form.
    pub submit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RequestVaultItemUseError {
    #[error("attempt '{attempt_id}' already exists")]
    AlreadyStarted { attempt_id: AttemptId },
    #[error("a card charge needs an amount")]
    ChargeRequired,
    #[error("only a card charge carries an amount, not a {use_kind} use")]
    ChargeNotApplicable { use_kind: &'static str },
    #[error("a contact fill needs the origin of the page to fill")]
    OriginRequired,
    #[error("a {use_kind} use does not take an origin")]
    OriginNotApplicable { use_kind: &'static str },
    #[error("origin '{origin}' is not the login's own origin")]
    OriginMismatch { origin: Origin },
    #[error("only a contact fill can ask to submit, not a {use_kind} use")]
    SubmitNotApplicable { use_kind: &'static str },
}

impl RequestVaultItemUseError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::AlreadyStarted { .. } => "ATTEMPT_ALREADY_STARTED",
            Self::ChargeRequired => "CHARGE_REQUIRED",
            Self::ChargeNotApplicable { .. } => "CHARGE_NOT_APPLICABLE",
            Self::OriginRequired => "ORIGIN_REQUIRED",
            Self::OriginNotApplicable { .. } => "ORIGIN_NOT_APPLICABLE",
            Self::OriginMismatch { .. } => "ORIGIN_MISMATCH",
            Self::SubmitNotApplicable { .. } => "SUBMIT_NOT_APPLICABLE",
        }
    }
}

impl Decider for RequestVaultItemUse {
    type StreamId = AttemptId;
    type State = AttemptState;
    type Event = v1alpha1::VaultUseAttemptEvent;
    type DecideError = RequestVaultItemUseError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;
    const SNAPSHOT_CADENCE: SnapshotCadence = COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.attempt_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.exists() {
            return Err(RequestVaultItemUseError::AlreadyStarted {
                attempt_id: command.attempt_id.clone(),
            });
        }
        let evidence = &command.evidence;
        let use_kind = evidence.use_kind();
        match (use_kind, &command.charge) {
            (UseKind::CardCharge, None) => return Err(RequestVaultItemUseError::ChargeRequired),
            (UseKind::CardCharge, Some(_)) => {}
            (other, Some(_)) => {
                return Err(RequestVaultItemUseError::ChargeNotApplicable {
                    use_kind: other.as_str(),
                });
            }
            (_, None) => {}
        }
        match (use_kind, &command.origin) {
            (UseKind::ContactFill, None) => return Err(RequestVaultItemUseError::OriginRequired),
            (UseKind::ContactFill, Some(_)) | (UseKind::LoginSignIn, None) => {}
            (UseKind::LoginSignIn, Some(origin)) => {
                if evidence.login_origin() != Some(origin) {
                    return Err(RequestVaultItemUseError::OriginMismatch { origin: origin.clone() });
                }
            }
            (other, Some(_)) => {
                return Err(RequestVaultItemUseError::OriginNotApplicable {
                    use_kind: other.as_str(),
                });
            }
            (_, None) => {}
        }
        if command.submit && use_kind != UseKind::ContactFill {
            return Err(RequestVaultItemUseError::SubmitNotApplicable {
                use_kind: use_kind.as_str(),
            });
        }
        Ok(Decision::event(attempt_event(v1alpha1::VaultUseAttemptStarted {
            attempt_id: command.attempt_id.to_proto().into(),
            grant_id: evidence.grant_id().to_proto().into(),
            project_id: evidence.project_id().to_proto().into(),
            item_id: evidence.item_id().to_proto().into(),
            agent_id: evidence.agent_id().to_proto().into(),
            session_id: command.session_id.to_proto().into(),
            use_kind: use_kind.to_proto(),
            charge: command.charge.as_ref().map(Money::to_proto).into(),
            origin: command.origin.as_ref().map(|origin| origin.as_str().to_owned()),
            submit: command.submit.then_some(true),
        })))
    }
}

/// Claims the call of a started attempt for one processor instance.
///
/// The first claim carries `claims_seen: 0`. A takeover of a claim that went
/// quiet carries the claim number it observed, so of several instances racing
/// for the same takeover only one append wins. Time is not decided here: the
/// service decides when a claim has gone quiet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimVaultUseAttempt {
    pub attempt_id: AttemptId,
    pub dispatch_id: DispatchId,
    pub claims_seen: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClaimVaultUseAttemptError {
    #[error("attempt '{attempt_id}' has no stream")]
    NotFound { attempt_id: AttemptId },
    #[error("attempt '{attempt_id}' already has an outcome: {status}")]
    AlreadyCompleted {
        attempt_id: AttemptId,
        status: &'static str,
    },
    #[error("attempt '{attempt_id}' is at claim {actual}, not {expected}")]
    ClaimMoved {
        attempt_id: AttemptId,
        expected: u32,
        actual: u32,
    },
}

impl ClaimVaultUseAttemptError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "ATTEMPT_NOT_FOUND",
            Self::AlreadyCompleted { .. } => "ATTEMPT_ALREADY_COMPLETED",
            Self::ClaimMoved { .. } => "ATTEMPT_CLAIM_MOVED",
        }
    }
}

impl Decider for ClaimVaultUseAttempt {
    type StreamId = AttemptId;
    type State = AttemptState;
    type Event = v1alpha1::VaultUseAttemptEvent;
    type DecideError = ClaimVaultUseAttemptError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.attempt_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let (Some(status), Some(item_id)) = (state.status(), state.item_id()) else {
            return Err(ClaimVaultUseAttemptError::NotFound {
                attempt_id: command.attempt_id.clone(),
            });
        };
        if status != AttemptStatus::Started {
            return Err(ClaimVaultUseAttemptError::AlreadyCompleted {
                attempt_id: command.attempt_id.clone(),
                status: status.as_str(),
            });
        }
        if state.claim_number() != command.claims_seen {
            return Err(ClaimVaultUseAttemptError::ClaimMoved {
                attempt_id: command.attempt_id.clone(),
                expected: command.claims_seen,
                actual: state.claim_number(),
            });
        }
        Ok(Decision::event(attempt_event(v1alpha1::VaultUseAttemptDispatched {
            attempt_id: command.attempt_id.to_proto().into(),
            item_id: item_id.to_proto().into(),
            dispatch_id: command.dispatch_id.as_str().to_string(),
            claim_number: command.claims_seen + 1,
        })))
    }
}

/// What a processor reports: the use worked, with its non-secret detail, or it
/// failed for a reason that applies to the use kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UseOutcome<S> {
    Succeeded(S),
    Failed(UseFailureReason),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CompleteUseError {
    #[error("attempt '{attempt_id}' has no stream")]
    NotFound { attempt_id: AttemptId },
    #[error("attempt '{attempt_id}' already has an outcome: {status}")]
    AlreadyCompleted {
        attempt_id: AttemptId,
        status: &'static str,
    },
    #[error("attempt '{attempt_id}' is a {actual} use, not a {expected} use")]
    WrongUseKind {
        attempt_id: AttemptId,
        expected: &'static str,
        actual: &'static str,
    },
    #[error("failure reason {reason} does not apply to a {use_kind} use")]
    ReasonNotApplicable {
        reason: &'static str,
        use_kind: &'static str,
    },
}

impl CompleteUseError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "ATTEMPT_NOT_FOUND",
            Self::AlreadyCompleted { .. } => "ATTEMPT_ALREADY_COMPLETED",
            Self::WrongUseKind { .. } => "ATTEMPT_WRONG_USE_KIND",
            Self::ReasonNotApplicable { .. } => "FAILURE_REASON_NOT_APPLICABLE",
        }
    }
}

fn check_open(
    state: &AttemptState,
    attempt_id: &AttemptId,
    expected: UseKind,
    failure: Option<UseFailureReason>,
) -> Result<crate::domain::ItemId, CompleteUseError> {
    let (Some(status), Some(actual), Some(item_id)) = (state.status(), state.use_kind(), state.item_id()) else {
        return Err(CompleteUseError::NotFound {
            attempt_id: attempt_id.clone(),
        });
    };
    if status != AttemptStatus::Started {
        return Err(CompleteUseError::AlreadyCompleted {
            attempt_id: attempt_id.clone(),
            status: status.as_str(),
        });
    }
    if actual != expected {
        return Err(CompleteUseError::WrongUseKind {
            attempt_id: attempt_id.clone(),
            expected: expected.as_str(),
            actual: actual.as_str(),
        });
    }
    if let Some(reason) = failure
        && !reason.applies_to(expected)
    {
        return Err(CompleteUseError::ReasonNotApplicable {
            reason: reason.as_str(),
            use_kind: expected.as_str(),
        });
    }
    Ok(item_id)
}

macro_rules! complete_decider {
    ($command:ty, $use_kind:expr) => {
        impl Decider for $command {
            type StreamId = AttemptId;
            type State = AttemptState;
            type Event = v1alpha1::VaultUseAttemptEvent;
            type DecideError = CompleteUseError;
            const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
            const SNAPSHOT_CADENCE: SnapshotCadence = COMMAND_SNAPSHOT_CADENCE;

            fn stream_id(&self) -> &Self::StreamId {
                &self.attempt_id
            }

            fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
                let failure = match &command.outcome {
                    UseOutcome::Failed(reason) => Some(*reason),
                    UseOutcome::Succeeded(_) => None,
                };
                let item_id = check_open(state, &command.attempt_id, $use_kind, failure)?;
                Ok(Decision::event(attempt_event(command.event(&item_id))))
            }
        }
    };
}

/// Records the outcome of signing in with a login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompleteLoginSignIn {
    pub attempt_id: AttemptId,
    pub outcome: UseOutcome<Website>,
}

impl CompleteLoginSignIn {
    fn event(&self, item_id: &crate::domain::ItemId) -> trogonai_proto::agent_vault::VaultUseAttemptEventCase {
        match &self.outcome {
            UseOutcome::Succeeded(website) => v1alpha1::LoginSignedIn {
                attempt_id: self.attempt_id.to_proto().into(),
                item_id: item_id.to_proto().into(),
                website: website.as_str().to_string(),
            }
            .into(),
            UseOutcome::Failed(reason) => v1alpha1::LoginSignInFailed {
                attempt_id: self.attempt_id.to_proto().into(),
                item_id: item_id.to_proto().into(),
                reason: reason.to_proto(),
            }
            .into(),
        }
    }
}
complete_decider!(CompleteLoginSignIn, UseKind::LoginSignIn);

/// What a successful bind produced: the variable and the lease that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentBinding {
    pub variable_name: VariableName,
    pub lease_id: LeaseId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompleteEnvironmentSecretBind {
    pub attempt_id: AttemptId,
    pub outcome: UseOutcome<EnvironmentBinding>,
}

impl CompleteEnvironmentSecretBind {
    fn event(&self, item_id: &crate::domain::ItemId) -> trogonai_proto::agent_vault::VaultUseAttemptEventCase {
        match &self.outcome {
            UseOutcome::Succeeded(binding) => v1alpha1::EnvironmentSecretBound {
                attempt_id: self.attempt_id.to_proto().into(),
                item_id: item_id.to_proto().into(),
                variable_name: binding.variable_name.as_str().to_string(),
                lease_id: binding.lease_id.as_str().to_string(),
            }
            .into(),
            UseOutcome::Failed(reason) => v1alpha1::EnvironmentSecretBindFailed {
                attempt_id: self.attempt_id.to_proto().into(),
                item_id: item_id.to_proto().into(),
                reason: reason.to_proto(),
            }
            .into(),
        }
    }
}
complete_decider!(CompleteEnvironmentSecretBind, UseKind::EnvironmentBind);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompleteContactFill {
    pub attempt_id: AttemptId,
    pub outcome: UseOutcome<()>,
}

impl CompleteContactFill {
    fn event(&self, item_id: &crate::domain::ItemId) -> trogonai_proto::agent_vault::VaultUseAttemptEventCase {
        match &self.outcome {
            UseOutcome::Succeeded(()) => v1alpha1::ContactFilled {
                attempt_id: self.attempt_id.to_proto().into(),
                item_id: item_id.to_proto().into(),
            }
            .into(),
            UseOutcome::Failed(reason) => v1alpha1::ContactFillFailed {
                attempt_id: self.attempt_id.to_proto().into(),
                item_id: item_id.to_proto().into(),
                reason: reason.to_proto(),
            }
            .into(),
        }
    }
}
complete_decider!(CompleteContactFill, UseKind::ContactFill);

/// What a successful charge produced: the processor's reference and the amount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardCharge {
    pub charge_ref: ProcessorChargeRef,
    pub amount: Money,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletePaymentCardCharge {
    pub attempt_id: AttemptId,
    pub outcome: UseOutcome<CardCharge>,
}

impl CompletePaymentCardCharge {
    fn event(&self, item_id: &crate::domain::ItemId) -> trogonai_proto::agent_vault::VaultUseAttemptEventCase {
        match &self.outcome {
            UseOutcome::Succeeded(charge) => v1alpha1::PaymentCardCharged {
                attempt_id: self.attempt_id.to_proto().into(),
                item_id: item_id.to_proto().into(),
                processor_charge_ref: charge.charge_ref.as_str().to_string(),
                amount: charge.amount.to_proto().into(),
            }
            .into(),
            UseOutcome::Failed(reason) => v1alpha1::PaymentCardChargeFailed {
                attempt_id: self.attempt_id.to_proto().into(),
                item_id: item_id.to_proto().into(),
                reason: reason.to_proto(),
            }
            .into(),
        }
    }
}
complete_decider!(CompletePaymentCardCharge, UseKind::CardCharge);
