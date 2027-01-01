use std::convert::Infallible;
use std::ops::Deref;

use buffa::{EnumValue, MessageField};
use trogon_decider::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogonai_agent_vault_proto::{VaultUseGrantEventCase, state_v1alpha1 as state, types_v1alpha1 as types, v1alpha1};

use crate::StateInvariantError;
use crate::domain::{AgentId, GrantId, ItemId, ProjectId, UseKind, VaultId};

/// Replayed state of one `VaultUseGrant` stream.
#[repr(transparent)]
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "state::VaultUseGrantState")]
pub struct GrantState(state::VaultUseGrantState);

impl GrantState {
    fn validate(&self) -> Result<(), StateInvariantError> {
        self.vault_id().ok_or(StateInvariantError("vault_id"))?;
        self.project_id().ok_or(StateInvariantError("project_id"))?;
        self.0.live.ok_or(StateInvariantError("live"))?;
        self.item_id().ok_or(StateInvariantError("item_id"))?;
        self.agent_id().ok_or(StateInvariantError("agent_id"))?;
        self.use_kind().ok_or(StateInvariantError("use_kind"))?;
        self.grant_id().ok_or(StateInvariantError("grant_id"))?;
        Ok(())
    }

    pub fn exists(&self) -> bool {
        self.0.grant_id.is_set()
    }

    pub fn is_live(&self) -> bool {
        self.0.live.unwrap_or(false)
    }

    pub fn grant_id(&self) -> Option<GrantId> {
        self.0.grant_id.as_option().and_then(|id| GrantId::try_from(id).ok())
    }

    pub fn vault_id(&self) -> Option<VaultId> {
        self.0.vault_id.as_option().and_then(|id| VaultId::try_from(id).ok())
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

    pub fn use_kind(&self) -> Option<UseKind> {
        self.0.use_kind.as_ref().and_then(|kind| UseKind::try_from(kind).ok())
    }
}

impl Deref for GrantState {
    type Target = state::VaultUseGrantState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TryFrom<state::VaultUseGrantState> for GrantState {
    type Error = StateInvariantError;

    fn try_from(value: state::VaultUseGrantState) -> Result<Self, Self::Error> {
        let mut state = Self(value);
        if state.0 != state::VaultUseGrantState::default() {
            state.validate()?;
            let version = recorded_identity_version(state.0.identity_version.as_ref())
                .map_err(|_| StateInvariantError("identity_version"))?;
            state.0.identity_version = Some(version.into());
        }
        Ok(state)
    }
}

impl From<GrantState> for state::VaultUseGrantState {
    fn from(value: GrantState) -> Self {
        value.0
    }
}

impl AsRef<state::VaultUseGrantState> for GrantState {
    fn as_ref(&self) -> &state::VaultUseGrantState {
        &self.0
    }
}

impl StateSnapshot for GrantState {
    type Payload = state::VaultUseGrantState;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error(transparent)]
    InvalidState(#[from] StateInvariantError),
    #[error("vault use grant event carries no event case")]
    MissingEvent,
    #[error("vault use grant event is missing {0}")]
    MissingField(&'static str),
    #[error("vault use grant was granted while still live")]
    AlreadyLive,
    #[error("vault use grant was revoked while not live")]
    NotLive,
    #[error("vault use grant was derived by an unknown identity version")]
    UnknownIdentityVersion,
    #[error("vault use grant event names another grant")]
    ForeignGrant,
}

impl Terminal for GrantState {
    type Outcome = Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        // A revoked grant can be issued again on the same stream.
        None
    }
}

/// The rule a grant id was derived by. Records written before the field existed
/// were derived under V1.
fn recorded_identity_version(
    recorded: Option<&EnumValue<types::GrantIdentityVersion>>,
) -> Result<types::GrantIdentityVersion, EvolveError> {
    let Some(recorded) = recorded else {
        return Ok(types::GrantIdentityVersion::GRANT_IDENTITY_VERSION_V1);
    };
    recorded
        .as_known()
        .filter(|version| *version != types::GrantIdentityVersion::GRANT_IDENTITY_VERSION_UNSPECIFIED)
        .ok_or(EvolveError::UnknownIdentityVersion)
}

pub fn evolve(
    state: state::VaultUseGrantState,
    event: &v1alpha1::VaultUseGrantEvent,
) -> Result<state::VaultUseGrantState, EvolveError> {
    GrantState::try_from(state)?.evolve(event).map(Into::into)
}

impl Evolve<v1alpha1::VaultUseGrantEvent> for GrantState {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::VaultUseGrantEvent) -> Result<Self, Self::Error> {
        let mut next = self;
        let state = &mut next.0;
        match event.event.as_ref().ok_or(EvolveError::MissingEvent)? {
            VaultUseGrantEventCase::VaultUseGranted(granted) => {
                if state.live.unwrap_or(false) {
                    return Err(EvolveError::AlreadyLive);
                }
                let grant_id = granted
                    .grant_id
                    .as_option()
                    .ok_or(EvolveError::MissingField("grant_id"))?;
                if state.grant_id.is_set()
                    && (state.item_id.as_option() != granted.item_id.as_option()
                        || state.agent_id.as_option() != granted.agent_id.as_option()
                        || state.use_kind != Some(granted.use_kind)
                        || !GrantId::try_from(grant_id).is_ok_and(|grant_id| {
                            state
                                .grant_id
                                .as_option()
                                .is_some_and(|stored| grant_id.matches(stored))
                        }))
                {
                    return Err(EvolveError::ForeignGrant);
                }
                state.identity_version = Some(recorded_identity_version(granted.identity_version.as_ref())?.into());
                state.grant_id = MessageField::some(grant_id.clone());
                state.vault_id = granted.vault_id.clone();
                state.project_id = granted.project_id.clone();
                state.item_id = granted.item_id.clone();
                state.agent_id = granted.agent_id.clone();
                state.use_kind = Some(granted.use_kind);
                state.live = Some(true);
                next.validate()?;
            }
            VaultUseGrantEventCase::VaultUseGrantRevoked(revoked) => {
                let grant_id = revoked
                    .grant_id
                    .as_option()
                    .ok_or(EvolveError::MissingField("grant_id"))?;
                if !GrantId::try_from(grant_id).is_ok_and(|grant_id| {
                    state
                        .grant_id
                        .as_option()
                        .is_some_and(|stored| grant_id.matches(stored))
                }) {
                    return Err(EvolveError::ForeignGrant);
                }
                if !state.live.unwrap_or(false) {
                    return Err(EvolveError::NotLive);
                }
                state.live = Some(false);
            }
        }
        Ok(next)
    }
}

/// The grant an event belongs to.
pub fn event_grant_id(event: &v1alpha1::VaultUseGrantEvent) -> Option<&types::GrantId> {
    match event.event.as_ref()? {
        VaultUseGrantEventCase::VaultUseGranted(e) => e.grant_id.as_option(),
        VaultUseGrantEventCase::VaultUseGrantRevoked(e) => e.grant_id.as_option(),
    }
}
