use std::ops::Deref;

use buffa::{EnumValue, MessageField};
use trogon_decider::{Evolve, StateSnapshot};
use trogonai_proto::agent_vault::{VaultUseGrantEventCase, state_v1alpha1 as state, types_v1alpha1 as types, v1alpha1};

use crate::domain::{AgentId, GrantId, ItemId, ProjectId, UseKind, VaultId};

/// Replayed state of one `VaultUseGrant` stream.
#[repr(transparent)]
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GrantState(state::VaultUseGrantState);

impl GrantState {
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

impl From<state::VaultUseGrantState> for GrantState {
    fn from(value: state::VaultUseGrantState) -> Self {
        Self(value)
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

impl Evolve<v1alpha1::VaultUseGrantEvent> for GrantState {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::VaultUseGrantEvent) -> Result<Self, Self::Error> {
        evolve(self.0, event).map(Self)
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
    mut state: state::VaultUseGrantState,
    event: &v1alpha1::VaultUseGrantEvent,
) -> Result<state::VaultUseGrantState, EvolveError> {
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
                && !GrantId::try_from(grant_id).is_ok_and(|grant_id| {
                    state
                        .grant_id
                        .as_option()
                        .is_some_and(|stored| grant_id.matches(stored))
                })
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
    Ok(state)
}

/// The grant an event belongs to.
pub fn event_grant_id(event: &v1alpha1::VaultUseGrantEvent) -> Option<&types::GrantId> {
    match event.event.as_ref()? {
        VaultUseGrantEventCase::VaultUseGranted(e) => e.grant_id.as_option(),
        VaultUseGrantEventCase::VaultUseGrantRevoked(e) => e.grant_id.as_option(),
    }
}
