use std::ops::Deref;

use buffa::{EnumValue, MessageField};
use trogon_decider::{Evolve, StateSnapshot, Terminal};
use trogonai_proto::agent_vault::{
    VaultUseAttemptEventCase as Case, state_v1alpha1 as state, types_v1alpha1 as types, v1alpha1,
};

use crate::domain::{
    AgentId, AttemptId, DispatchId, GrantId, ItemId, Money, Origin, ProjectId, SessionId, UseKind, UseKind as K,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttemptStatus {
    Started,
    Succeeded,
    Failed,
}

impl AttemptStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }

    const fn to_proto_enum(self) -> state::VaultUseAttemptStatus {
        match self {
            Self::Started => state::VaultUseAttemptStatus::VAULT_USE_ATTEMPT_STATUS_STARTED,
            Self::Succeeded => state::VaultUseAttemptStatus::VAULT_USE_ATTEMPT_STATUS_SUCCEEDED,
            Self::Failed => state::VaultUseAttemptStatus::VAULT_USE_ATTEMPT_STATUS_FAILED,
        }
    }

    fn from_proto(value: &EnumValue<state::VaultUseAttemptStatus>) -> Option<Self> {
        Some(match value.as_known()? {
            state::VaultUseAttemptStatus::VAULT_USE_ATTEMPT_STATUS_STARTED => Self::Started,
            state::VaultUseAttemptStatus::VAULT_USE_ATTEMPT_STATUS_SUCCEEDED => Self::Succeeded,
            state::VaultUseAttemptStatus::VAULT_USE_ATTEMPT_STATUS_FAILED => Self::Failed,
            state::VaultUseAttemptStatus::VAULT_USE_ATTEMPT_STATUS_UNSPECIFIED => return None,
        })
    }
}

/// Replayed state of one `VaultUseAttempt` stream.
#[repr(transparent)]
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AttemptState(state::VaultUseAttemptState);

impl AttemptState {
    pub fn exists(&self) -> bool {
        self.0.attempt_id.is_set()
    }

    pub fn status(&self) -> Option<AttemptStatus> {
        self.0.status.as_ref().and_then(AttemptStatus::from_proto)
    }

    pub fn attempt_id(&self) -> Option<AttemptId> {
        self.0
            .attempt_id
            .as_option()
            .and_then(|id| AttemptId::try_from(id).ok())
    }

    pub fn grant_id(&self) -> Option<GrantId> {
        self.0.grant_id.as_option().and_then(|id| GrantId::try_from(id).ok())
    }

    pub fn project_id(&self) -> Option<ProjectId> {
        self.0
            .project_id
            .as_option()
            .and_then(|id| ProjectId::try_from(id).ok())
    }

    pub fn item_id(&self) -> Option<ItemId> {
        self.0.item_id.as_option().and_then(|id| ItemId::try_from(id).ok())
    }

    pub fn agent_id(&self) -> Option<AgentId> {
        self.0.agent_id.as_option().and_then(|id| AgentId::try_from(id).ok())
    }

    pub fn session_id(&self) -> Option<SessionId> {
        self.0
            .session_id
            .as_option()
            .and_then(|id| SessionId::try_from(id).ok())
    }

    /// The amount of a card charge.
    pub fn charge(&self) -> Option<Money> {
        self.0.charge.as_option().and_then(|money| Money::try_from(money).ok())
    }

    /// The origin the use request named; `None` when it named none.
    pub fn origin(&self) -> Option<Origin> {
        self.0.origin.as_deref().and_then(|raw| Origin::parse(raw).ok())
    }

    /// Whether the use request asked the worker to submit the form it fills.
    pub fn submit(&self) -> bool {
        self.0.submit.unwrap_or(false)
    }

    /// How many times the call has been claimed. Zero until the first claim.
    pub fn claim_number(&self) -> u32 {
        self.0.claim_number.unwrap_or(0)
    }

    /// The processor instance that holds the latest claim.
    pub fn dispatch_id(&self) -> Option<DispatchId> {
        self.0
            .dispatch_id
            .as_deref()
            .and_then(|raw| DispatchId::parse(raw).ok())
    }

    pub fn use_kind(&self) -> Option<UseKind> {
        self.0.use_kind.as_ref().and_then(|kind| UseKind::try_from(kind).ok())
    }
}

impl Deref for AttemptState {
    type Target = state::VaultUseAttemptState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<state::VaultUseAttemptState> for AttemptState {
    fn from(value: state::VaultUseAttemptState) -> Self {
        Self(value)
    }
}

impl From<AttemptState> for state::VaultUseAttemptState {
    fn from(value: AttemptState) -> Self {
        value.0
    }
}

impl AsRef<state::VaultUseAttemptState> for AttemptState {
    fn as_ref(&self) -> &state::VaultUseAttemptState {
        &self.0
    }
}

impl StateSnapshot for AttemptState {
    type Payload = state::VaultUseAttemptState;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error("vault use attempt event carries no event case")]
    MissingEvent,
    #[error("vault use attempt event is missing {0}")]
    MissingField(&'static str),
    #[error("vault use attempt was started twice")]
    AlreadyStarted,
    #[error("vault use attempt outcome arrived before it started")]
    NotStarted,
    #[error("vault use attempt already has an outcome")]
    AlreadyCompleted,
    #[error("vault use attempt claim {got} does not follow claim {current}")]
    ClaimOutOfOrder { current: u32, got: u32 },
    #[error("vault use attempt event names another attempt")]
    ForeignAttempt,
    #[error("a card charge started without an amount, or another use started with one")]
    ChargeMismatch,
    #[error("vault use attempt outcome does not match the attempt's use kind")]
    WrongUseKind,
}

/// The final disposition of a use attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultUseAttemptOutcome {
    Succeeded,
    Failed,
}

impl Terminal for AttemptState {
    type Outcome = VaultUseAttemptOutcome;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        match self.status()? {
            AttemptStatus::Succeeded => Some(&VaultUseAttemptOutcome::Succeeded),
            AttemptStatus::Failed => Some(&VaultUseAttemptOutcome::Failed),
            AttemptStatus::Started => None,
        }
    }
}

impl Evolve<v1alpha1::VaultUseAttemptEvent> for AttemptState {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::VaultUseAttemptEvent) -> Result<Self, Self::Error> {
        evolve(self.0, event).map(Self)
    }
}

pub fn evolve(
    mut state: state::VaultUseAttemptState,
    event: &v1alpha1::VaultUseAttemptEvent,
) -> Result<state::VaultUseAttemptState, EvolveError> {
    let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;
    let (attempt_id, kind, status) = match case {
        Case::VaultUseAttemptStarted(started) => {
            if state.attempt_id.is_set() {
                return Err(EvolveError::AlreadyStarted);
            }
            state.attempt_id = MessageField::some(
                started
                    .attempt_id
                    .as_option()
                    .ok_or(EvolveError::MissingField("attempt_id"))?
                    .clone(),
            );
            state.grant_id = started.grant_id.clone();
            state.project_id = started.project_id.clone();
            state.item_id = started.item_id.clone();
            state.agent_id = started.agent_id.clone();
            state.session_id = started.session_id.clone();
            state.use_kind = Some(started.use_kind);
            let kind = UseKind::try_from(&started.use_kind).map_err(|_| EvolveError::MissingField("use_kind"))?;
            if (kind == UseKind::CardCharge) != started.charge.is_set() {
                return Err(EvolveError::ChargeMismatch);
            }
            state.charge = started.charge.clone();
            state.origin = started.origin.clone().filter(|origin| !origin.is_empty());
            state.submit = started.submit.filter(|submit| *submit);
            state.status = Some(EnumValue::from(AttemptStatus::Started.to_proto_enum()));
            return Ok(state);
        }
        Case::VaultUseAttemptDispatched(e) => {
            let attempt_id = e
                .attempt_id
                .as_option()
                .ok_or(EvolveError::MissingField("attempt_id"))?;
            match AttemptState(state.clone()).status() {
                None => return Err(EvolveError::NotStarted),
                Some(AttemptStatus::Started) => {}
                Some(_) => return Err(EvolveError::AlreadyCompleted),
            }
            if !AttemptId::try_from(attempt_id).is_ok_and(|attempt_id| {
                state
                    .attempt_id
                    .as_option()
                    .is_some_and(|stored| attempt_id.matches(stored))
            }) {
                return Err(EvolveError::ForeignAttempt);
            }
            if DispatchId::parse(e.dispatch_id.as_str()).is_err() {
                return Err(EvolveError::MissingField("dispatch_id"));
            }
            if e.claim_number != AttemptState(state.clone()).claim_number().wrapping_add(1) {
                return Err(EvolveError::ClaimOutOfOrder {
                    current: AttemptState(state.clone()).claim_number(),
                    got: e.claim_number,
                });
            }
            state.claim_number = Some(e.claim_number);
            state.dispatch_id = Some(e.dispatch_id.clone());
            return Ok(state);
        }
        Case::LoginSignedIn(e) => (&e.attempt_id, K::LoginSignIn, AttemptStatus::Succeeded),
        Case::LoginSignInFailed(e) => (&e.attempt_id, K::LoginSignIn, AttemptStatus::Failed),
        Case::EnvironmentSecretBound(e) => (&e.attempt_id, K::EnvironmentBind, AttemptStatus::Succeeded),
        Case::EnvironmentSecretBindFailed(e) => (&e.attempt_id, K::EnvironmentBind, AttemptStatus::Failed),
        Case::ContactFilled(e) => (&e.attempt_id, K::ContactFill, AttemptStatus::Succeeded),
        Case::ContactFillFailed(e) => (&e.attempt_id, K::ContactFill, AttemptStatus::Failed),
        Case::PaymentCardCharged(e) => (&e.attempt_id, K::CardCharge, AttemptStatus::Succeeded),
        Case::PaymentCardChargeFailed(e) => (&e.attempt_id, K::CardCharge, AttemptStatus::Failed),
    };
    let current = AttemptState(state.clone());
    match current.status() {
        None => return Err(EvolveError::NotStarted),
        Some(AttemptStatus::Started) => {}
        Some(_) => return Err(EvolveError::AlreadyCompleted),
    }
    let attempt_id = attempt_id.as_option().ok_or(EvolveError::MissingField("attempt_id"))?;
    if !AttemptId::try_from(attempt_id).is_ok_and(|attempt_id| {
        state
            .attempt_id
            .as_option()
            .is_some_and(|stored| attempt_id.matches(stored))
    }) {
        return Err(EvolveError::ForeignAttempt);
    }
    if current.use_kind() != Some(kind) {
        return Err(EvolveError::WrongUseKind);
    }
    state.status = Some(EnumValue::from(status.to_proto_enum()));
    Ok(state)
}

/// The attempt an event belongs to.
pub fn event_attempt_id(event: &v1alpha1::VaultUseAttemptEvent) -> Option<&types::AttemptId> {
    match event.event.as_ref()? {
        Case::VaultUseAttemptStarted(e) => e.attempt_id.as_option(),
        Case::VaultUseAttemptDispatched(e) => e.attempt_id.as_option(),
        Case::LoginSignedIn(e) => e.attempt_id.as_option(),
        Case::LoginSignInFailed(e) => e.attempt_id.as_option(),
        Case::EnvironmentSecretBound(e) => e.attempt_id.as_option(),
        Case::EnvironmentSecretBindFailed(e) => e.attempt_id.as_option(),
        Case::ContactFilled(e) => e.attempt_id.as_option(),
        Case::ContactFillFailed(e) => e.attempt_id.as_option(),
        Case::PaymentCardCharged(e) => e.attempt_id.as_option(),
        Case::PaymentCardChargeFailed(e) => e.attempt_id.as_option(),
    }
}
