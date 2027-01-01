use std::collections::HashSet;
use std::convert::Infallible;
use std::ops::Deref;

use buffa::{EnumValue, MessageField};
use trogon_decider::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogonai_agent_vault_proto::{AgentVaultEventCase, state_v1alpha1 as state, types_v1alpha1 as types, v1alpha1};

use super::Admission;
use crate::StateInvariantError;
use crate::domain::{ItemId, ItemKind, PrincipalId, ProjectId, VariableName, VaultId};

/// Replayed state of one `AgentVault` stream: whether the vault is open, who
/// owns it and which items it admitted. The membership and uniqueness boundary
/// of ADR#0119, section 4.
#[repr(transparent)]
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "state::AgentVaultState")]
pub struct VaultState(state::AgentVaultState);

impl TryFrom<&state::AdmittedItem> for Admission {
    type Error = StateInvariantError;

    fn try_from(item: &state::AdmittedItem) -> Result<Self, Self::Error> {
        let kind = ItemKind::try_from(&item.item_kind).map_err(|_| StateInvariantError("item_kind"))?;
        match (kind, item.variable_name.as_deref()) {
            (ItemKind::Login, None) => Ok(Self::Login),
            (ItemKind::PaymentCard, None) => Ok(Self::PaymentCard),
            (ItemKind::Contact, None) => Ok(Self::Contact),
            (ItemKind::EnvironmentSecret, Some(name)) => VariableName::parse(name)
                .map(Self::EnvironmentSecret)
                .map_err(|_| StateInvariantError("variable_name")),
            _ => Err(StateInvariantError("variable_name")),
        }
    }
}

impl VaultState {
    fn validate(&self) -> Result<(), StateInvariantError> {
        self.project_id().ok_or(StateInvariantError("project_id"))?;
        self.vault_id().ok_or(StateInvariantError("vault_id"))?;
        self.0
            .owner_principal_id
            .as_option()
            .and_then(|id| PrincipalId::try_from(id).ok())
            .ok_or(StateInvariantError("owner_principal_id"))?;
        if !self.0.open.ok_or(StateInvariantError("open"))? && !self.0.items.is_empty() {
            return Err(StateInvariantError("items"));
        }
        let mut items = HashSet::new();
        let mut names = HashSet::new();
        for item in &self.0.items {
            let id = item
                .item_id
                .as_option()
                .and_then(|id| ItemId::try_from(id).ok())
                .ok_or(StateInvariantError("item_id"))?;
            if !items.insert(id) {
                return Err(StateInvariantError("item_id"));
            }
            if let Admission::EnvironmentSecret(name) = Admission::try_from(item)?
                && !names.insert(name)
            {
                return Err(StateInvariantError("variable_name"));
            }
        }
        Ok(())
    }

    pub(crate) fn admission(&self, item_id: &ItemId) -> Option<Admission> {
        self.admitted(item_id).and_then(|item| Admission::try_from(item).ok())
    }

    /// Whether an `AgentVaultOpened` exists on this stream.
    pub fn exists(&self) -> bool {
        self.0.vault_id.is_set()
    }

    pub fn is_open(&self) -> bool {
        self.0.open.unwrap_or(false)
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

    pub fn is_owned_by(&self, principal: &PrincipalId) -> bool {
        self.0
            .owner_principal_id
            .as_option()
            .is_some_and(|owner| principal.matches(owner))
    }

    /// How many items the vault has admitted and not released.
    pub fn admitted_count(&self) -> usize {
        self.0.items.len()
    }

    pub fn admits(&self, item_id: &ItemId) -> bool {
        self.admitted(item_id).is_some()
    }

    /// The kind an admitted item was admitted as.
    pub fn admitted_kind(&self, item_id: &ItemId) -> Option<ItemKind> {
        self.admitted(item_id)
            .and_then(|item| ItemKind::try_from(&item.item_kind).ok())
    }

    /// The variable name an admitted environment secret holds.
    pub fn admitted_variable_name(&self, item_id: &ItemId) -> Option<VariableName> {
        self.admitted(item_id)
            .and_then(|item| item.variable_name.clone())
            .and_then(|name| VariableName::parse(name).ok())
    }

    /// Whether a live (admitted, not released) item already holds `name`.
    pub fn holds_variable_name(&self, name: &VariableName) -> bool {
        self.0
            .items
            .iter()
            .any(|item| item.variable_name.as_deref() == Some(name.as_str()))
    }

    fn admitted(&self, item_id: &ItemId) -> Option<&state::AdmittedItem> {
        self.0
            .items
            .iter()
            .find(|item| item.item_id.as_option().is_some_and(|id| item_id.matches(id)))
    }
}

impl Deref for VaultState {
    type Target = state::AgentVaultState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TryFrom<state::AgentVaultState> for VaultState {
    type Error = StateInvariantError;

    fn try_from(value: state::AgentVaultState) -> Result<Self, Self::Error> {
        let mut state = Self(value);
        if state.0 != state::AgentVaultState::default() {
            state.validate()?;
            let version = recorded_identity_version(state.0.identity_version.as_ref())
                .map_err(|_| StateInvariantError("identity_version"))?;
            state.0.identity_version = Some(version.into());
        }
        Ok(state)
    }
}

impl From<VaultState> for state::AgentVaultState {
    fn from(value: VaultState) -> Self {
        value.0
    }
}

impl AsRef<state::AgentVaultState> for VaultState {
    fn as_ref(&self) -> &state::AgentVaultState {
        &self.0
    }
}

impl StateSnapshot for VaultState {
    type Payload = state::AgentVaultState;
}

/// A history no valid command could have produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error(transparent)]
    InvalidState(#[from] StateInvariantError),
    #[error("agent vault event carries no event case")]
    MissingEvent,
    #[error("agent vault event is missing {0}")]
    MissingField(&'static str),
    #[error("agent vault is already open")]
    AlreadyOpen,
    #[error("agent vault event arrived before AgentVaultOpened")]
    NotOpened,
    #[error("agent vault event arrived after AgentVaultClosed")]
    Closed,
    #[error("agent vault event names another vault")]
    ForeignVault,
    #[error("agent vault was derived by an unknown identity version")]
    UnknownIdentityVersion,
    #[error("agent vault was reopened under another owner or project")]
    ReopenedUnderAnotherIdentity,
    #[error("agent vault closed with items still admitted")]
    ClosedWithItems,
    #[error("item is already admitted")]
    DuplicateItem,
    #[error("item is not admitted")]
    UnknownItem,
}

impl Terminal for VaultState {
    type Outcome = Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        // A closed vault can reopen on the same stream.
        None
    }
}

macro_rules! req {
    ($field:expr, $name:literal) => {
        $field.as_option().ok_or(EvolveError::MissingField($name))?
    };
}

/// The rule a vault id was derived by. Records written before the field existed
/// were derived under V1.
fn recorded_identity_version(
    recorded: Option<&EnumValue<types::VaultIdentityVersion>>,
) -> Result<types::VaultIdentityVersion, EvolveError> {
    let Some(recorded) = recorded else {
        return Ok(types::VaultIdentityVersion::VAULT_IDENTITY_VERSION_V1);
    };
    recorded
        .as_known()
        .filter(|version| *version != types::VaultIdentityVersion::VAULT_IDENTITY_VERSION_UNSPECIFIED)
        .ok_or(EvolveError::UnknownIdentityVersion)
}

pub fn evolve(
    state: state::AgentVaultState,
    event: &v1alpha1::AgentVaultEvent,
) -> Result<state::AgentVaultState, EvolveError> {
    VaultState::try_from(state)?.evolve(event).map(Into::into)
}

impl Evolve<v1alpha1::AgentVaultEvent> for VaultState {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::AgentVaultEvent) -> Result<Self, Self::Error> {
        let mut next = self;
        let state = &mut next.0;
        let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;
        if let AgentVaultEventCase::AgentVaultOpened(opened) = case {
            if state.open.unwrap_or(false) {
                return Err(EvolveError::AlreadyOpen);
            }
            let vault_id = req!(opened.vault_id, "vault_id");
            let project_id = req!(opened.project_id, "project_id");
            let owner = req!(opened.owner_principal_id, "owner_principal_id");
            let identity_version = recorded_identity_version(opened.identity_version.as_ref())?;
            if state.vault_id.is_set()
                && (state.project_id.as_option() != Some(project_id)
                    || state.owner_principal_id.as_option() != Some(owner)
                    || !VaultId::try_from(vault_id).is_ok_and(|vault_id| {
                        state
                            .vault_id
                            .as_option()
                            .is_some_and(|stored| vault_id.matches(stored))
                    }))
            {
                return Err(EvolveError::ReopenedUnderAnotherIdentity);
            }
            state.vault_id = MessageField::some(vault_id.clone());
            state.project_id = MessageField::some(project_id.clone());
            state.owner_principal_id = MessageField::some(owner.clone());
            state.identity_version = Some(identity_version.into());
            state.open = Some(true);
            next.validate()?;
            return Ok(next);
        }
        if !state.vault_id.is_set() {
            return Err(EvolveError::NotOpened);
        }
        if !state.open.unwrap_or(false) {
            return Err(EvolveError::Closed);
        }
        match case {
            AgentVaultEventCase::AgentVaultOpened(_) => return Err(EvolveError::AlreadyOpen),
            AgentVaultEventCase::AgentVaultClosed(closed) => {
                let vault_id = req!(closed.vault_id, "vault_id");
                if !VaultId::try_from(vault_id).is_ok_and(|vault_id| {
                    state
                        .vault_id
                        .as_option()
                        .is_some_and(|stored| vault_id.matches(stored))
                }) {
                    return Err(EvolveError::ForeignVault);
                }
                if !state.items.is_empty() {
                    return Err(EvolveError::ClosedWithItems);
                }
                state.open = Some(false);
            }
            AgentVaultEventCase::VaultItemAdmitted(admitted) => {
                let vault_id = req!(admitted.vault_id, "vault_id");
                if !VaultId::try_from(vault_id).is_ok_and(|vault_id| {
                    state
                        .vault_id
                        .as_option()
                        .is_some_and(|stored| vault_id.matches(stored))
                }) {
                    return Err(EvolveError::ForeignVault);
                }
                let raw_id = req!(admitted.item_id, "item_id");
                let id = ItemId::try_from(raw_id).map_err(|_| StateInvariantError("item_id"))?;
                if state
                    .items
                    .iter()
                    .any(|item| item.item_id.as_option().is_some_and(|stored| id.matches(stored)))
                {
                    return Err(EvolveError::DuplicateItem);
                }
                let item = state::AdmittedItem {
                    item_id: MessageField::some(raw_id.clone()),
                    item_kind: admitted.item_kind,
                    variable_name: admitted.variable_name.clone(),
                };
                if let Admission::EnvironmentSecret(name) = Admission::try_from(&item)?
                    && state
                        .items
                        .iter()
                        .any(|item| item.variable_name.as_deref() == Some(name.as_str()))
                {
                    return Err(StateInvariantError("variable_name").into());
                }
                state.items.push(item);
            }
            AgentVaultEventCase::VaultItemReleased(released) => {
                let vault_id = req!(released.vault_id, "vault_id");
                if !VaultId::try_from(vault_id).is_ok_and(|vault_id| {
                    state
                        .vault_id
                        .as_option()
                        .is_some_and(|stored| vault_id.matches(stored))
                }) {
                    return Err(EvolveError::ForeignVault);
                }
                let item_id = req!(released.item_id, "item_id");
                let before = state.items.len();
                state.items.retain(|item| {
                    !ItemId::try_from(item_id)
                        .is_ok_and(|item_id| item.item_id.as_option().is_some_and(|stored| item_id.matches(stored)))
                });
                if state.items.len() == before {
                    return Err(EvolveError::UnknownItem);
                }
            }
        }
        Ok(next)
    }
}
