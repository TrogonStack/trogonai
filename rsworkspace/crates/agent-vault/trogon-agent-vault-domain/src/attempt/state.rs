use std::ops::Deref;

use buffa::{EnumValue, MessageField};
use trogon_decider::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogonai_agent_vault_proto::{
    VaultUseAttemptEventCase as Case, state_v1alpha1 as state, types_v1alpha1 as types, v1alpha1,
};

use crate::StateInvariantError;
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
#[serde(try_from = "state::VaultUseAttemptState")]
pub struct AttemptState(state::VaultUseAttemptState);

impl AttemptState {
    fn validate(&self) -> Result<(), StateInvariantError> {
        self.attempt_id().ok_or(StateInvariantError("attempt_id"))?;
        self.project_id().ok_or(StateInvariantError("project_id"))?;
        self.session_id().ok_or(StateInvariantError("session_id"))?;
        self.status().ok_or(StateInvariantError("status"))?;
        self.item_id().ok_or(StateInvariantError("item_id"))?;
        self.agent_id().ok_or(StateInvariantError("agent_id"))?;
        self.grant_id().ok_or(StateInvariantError("grant_id"))?;
        let kind = self.use_kind().ok_or(StateInvariantError("use_kind"))?;
        if (kind == UseKind::CardCharge) != self.0.charge.is_set()
            || (self.0.charge.is_set() && self.charge().is_none())
        {
            return Err(StateInvariantError("charge"));
        }
        // Contact attempts recorded before origins were introduced have none.
        if self.0.origin.is_some()
            && (!matches!(kind, UseKind::LoginSignIn | UseKind::ContactFill) || self.origin().is_none())
        {
            return Err(StateInvariantError("origin"));
        }
        if self.submit() && kind != UseKind::ContactFill {
            return Err(StateInvariantError("submit"));
        }
        match (self.0.claim_number, &self.0.dispatch_id) {
            (None, None) => Ok(()),
            (Some(1..), Some(_)) if self.dispatch_id().is_some() => Ok(()),
            _ => Err(StateInvariantError("dispatch_id")),
        }
    }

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

impl TryFrom<state::VaultUseAttemptState> for AttemptState {
    type Error = StateInvariantError;

    fn try_from(value: state::VaultUseAttemptState) -> Result<Self, Self::Error> {
        let state = Self(value);
        if state.0 != state::VaultUseAttemptState::default() {
            state.validate()?;
        }
        Ok(state)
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
    #[error(transparent)]
    InvalidState(#[from] StateInvariantError),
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
pub enum VaultUseAttemptTerminalReason {
    Succeeded,
    Failed,
}

impl Terminal for AttemptState {
    type Reason = VaultUseAttemptTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        match state.status()? {
            AttemptStatus::Succeeded => Some(VaultUseAttemptTerminalReason::Succeeded),
            AttemptStatus::Failed => Some(VaultUseAttemptTerminalReason::Failed),
            AttemptStatus::Started => None,
        }
    }
}

pub fn evolve(
    state: state::VaultUseAttemptState,
    event: &v1alpha1::VaultUseAttemptEvent,
) -> Result<state::VaultUseAttemptState, EvolveError> {
    AttemptState::try_from(state)?.evolve(event).map(Into::into)
}

impl Evolve<v1alpha1::VaultUseAttemptEvent> for AttemptState {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::VaultUseAttemptEvent) -> Result<Self, Self::Error> {
        let mut next = self;
        let state = &mut next.0;
        let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;
        let (attempt_id, item_id, kind, status) = match case {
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
                next.validate()?;
                return Ok(next);
            }
            Case::VaultUseAttemptDispatched(e) => {
                let attempt_id = e
                    .attempt_id
                    .as_option()
                    .ok_or(EvolveError::MissingField("attempt_id"))?;
                match state.status.as_ref().and_then(AttemptStatus::from_proto) {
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
                if e.item_id.as_option() != state.item_id.as_option() {
                    return Err(StateInvariantError("item_id").into());
                }
                if DispatchId::parse(e.dispatch_id.as_str()).is_err() {
                    return Err(EvolveError::MissingField("dispatch_id"));
                }
                let current = state.claim_number.unwrap_or(0);
                if current.checked_add(1) != Some(e.claim_number) {
                    return Err(EvolveError::ClaimOutOfOrder {
                        current,
                        got: e.claim_number,
                    });
                }
                state.claim_number = Some(e.claim_number);
                state.dispatch_id = Some(e.dispatch_id.clone());
                return Ok(next);
            }
            Case::LoginSignedIn(e) => (&e.attempt_id, &e.item_id, K::LoginSignIn, AttemptStatus::Succeeded),
            Case::LoginSignInFailed(e) => (&e.attempt_id, &e.item_id, K::LoginSignIn, AttemptStatus::Failed),
            Case::EnvironmentSecretBound(e) => {
                (&e.attempt_id, &e.item_id, K::EnvironmentBind, AttemptStatus::Succeeded)
            }
            Case::EnvironmentSecretBindFailed(e) => {
                (&e.attempt_id, &e.item_id, K::EnvironmentBind, AttemptStatus::Failed)
            }
            Case::ContactFilled(e) => (&e.attempt_id, &e.item_id, K::ContactFill, AttemptStatus::Succeeded),
            Case::ContactFillFailed(e) => (&e.attempt_id, &e.item_id, K::ContactFill, AttemptStatus::Failed),
            Case::PaymentCardCharged(e) => (&e.attempt_id, &e.item_id, K::CardCharge, AttemptStatus::Succeeded),
            Case::PaymentCardChargeFailed(e) => (&e.attempt_id, &e.item_id, K::CardCharge, AttemptStatus::Failed),
        };
        match state.status.as_ref().and_then(AttemptStatus::from_proto) {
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
        if item_id.as_option() != state.item_id.as_option() {
            return Err(StateInvariantError("item_id").into());
        }
        if state.use_kind != Some(kind.to_proto()) {
            return Err(EvolveError::WrongUseKind);
        }
        state.status = Some(EnumValue::from(status.to_proto_enum()));
        Ok(next)
    }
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
