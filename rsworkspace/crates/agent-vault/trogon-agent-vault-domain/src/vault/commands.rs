//! The four vault-stream commands. Admission, the variable-name check and close
//! are all decided against this one stream's state with `StreamUnchanged`, so
//! two concurrent adds of one name cannot both succeed and an add cannot race a
//! close (ADR#0119, section 4).

use trogon_decider::{Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::agent_vault::v1alpha1;

use super::state::VaultState;
use crate::constants::COMMAND_SNAPSHOT_CADENCE;
use crate::domain::{ItemId, ItemKind, PrincipalId, ProjectId, VariableName, VaultId};

fn vault_event(payload: impl Into<trogonai_proto::agent_vault::AgentVaultEventCase>) -> v1alpha1::AgentVaultEvent {
    v1alpha1::AgentVaultEvent {
        event: Some(payload.into()),
    }
}

/// Opens `owner`'s vault in `project`. The vault id is derived from the two, so
/// the stream is the uniqueness boundary: an open vault refuses a second open and
/// a closed vault opens again on the same stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAgentVault {
    vault_id: VaultId,
    project_id: ProjectId,
    owner: PrincipalId,
}

impl OpenAgentVault {
    pub fn new(project_id: ProjectId, owner: PrincipalId) -> Self {
        Self {
            vault_id: VaultId::for_owner(&project_id, &owner),
            project_id,
            owner,
        }
    }

    pub fn vault_id(&self) -> &VaultId {
        &self.vault_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpenAgentVaultError {
    #[error("agent vault '{vault_id}' is already open")]
    AlreadyOpen { vault_id: VaultId },
}

impl OpenAgentVaultError {
    /// Stable reason code within [`crate::constants::AGENT_VAULT_ERROR_DOMAIN`].
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::AlreadyOpen { .. } => "VAULT_ALREADY_OPEN",
        }
    }
}

impl Decider for OpenAgentVault {
    type StreamId = VaultId;
    type State = VaultState;
    type Event = v1alpha1::AgentVaultEvent;
    type DecideError = OpenAgentVaultError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.vault_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.is_open() {
            return Err(OpenAgentVaultError::AlreadyOpen {
                vault_id: command.vault_id.clone(),
            });
        }
        Ok(Decision::event(vault_event(v1alpha1::AgentVaultOpened {
            vault_id: command.vault_id.to_proto().into(),
            project_id: command.project_id.to_proto().into(),
            owner_principal_id: command.owner.to_proto().into(),
            identity_version: Some(VaultId::IDENTITY_VERSION.into()),
        })))
    }
}

/// What an item is admitted as. An environment secret is admitted with the
/// variable name it will hold, so the name check needs no other kind's fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    Login,
    PaymentCard,
    Contact,
    EnvironmentSecret(VariableName),
}

impl Admission {
    pub const fn kind(&self) -> ItemKind {
        match self {
            Self::Login => ItemKind::Login,
            Self::PaymentCard => ItemKind::PaymentCard,
            Self::Contact => ItemKind::Contact,
            Self::EnvironmentSecret(_) => ItemKind::EnvironmentSecret,
        }
    }
}

/// Admits `item_id` to the vault: the first half of every add, issued before the
/// item's own `Add*` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmitVaultItem {
    pub vault_id: VaultId,
    /// The caller. Only the vault's owner adds items.
    pub owner: PrincipalId,
    pub item_id: ItemId,
    pub admission: Admission,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdmitVaultItemError {
    #[error("agent vault '{vault_id}' is not open")]
    VaultNotOpen { vault_id: VaultId },
    #[error("principal '{principal}' does not own agent vault '{vault_id}'")]
    NotOwner { vault_id: VaultId, principal: PrincipalId },
    #[error("item '{item_id}' is already admitted to agent vault '{vault_id}'")]
    ItemAlreadyAdmitted { vault_id: VaultId, item_id: ItemId },
    #[error("a live item in agent vault '{vault_id}' already holds variable name '{variable_name}'")]
    VariableNameTaken {
        vault_id: VaultId,
        variable_name: VariableName,
    },
}

impl AdmitVaultItemError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::VaultNotOpen { .. } => "VAULT_NOT_OPEN",
            Self::NotOwner { .. } => "NOT_VAULT_OWNER",
            Self::ItemAlreadyAdmitted { .. } => "ITEM_ALREADY_ADMITTED",
            Self::VariableNameTaken { .. } => "VARIABLE_NAME_TAKEN",
        }
    }
}

impl Decider for AdmitVaultItem {
    type StreamId = VaultId;
    type State = VaultState;
    type Event = v1alpha1::AgentVaultEvent;
    type DecideError = AdmitVaultItemError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.vault_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let vault_id = command.vault_id.clone();
        if !state.is_open() {
            return Err(AdmitVaultItemError::VaultNotOpen { vault_id });
        }
        if !state.is_owned_by(&command.owner) {
            return Err(AdmitVaultItemError::NotOwner {
                vault_id,
                principal: command.owner.clone(),
            });
        }
        if state.admits(&command.item_id) {
            return Err(AdmitVaultItemError::ItemAlreadyAdmitted {
                vault_id,
                item_id: command.item_id.clone(),
            });
        }
        let variable_name = match &command.admission {
            Admission::EnvironmentSecret(name) => {
                if state.holds_variable_name(name) {
                    return Err(AdmitVaultItemError::VariableNameTaken {
                        vault_id,
                        variable_name: name.clone(),
                    });
                }
                Some(name.as_str().to_string())
            }
            Admission::Login | Admission::PaymentCard | Admission::Contact => None,
        };
        Ok(Decision::event(vault_event(v1alpha1::VaultItemAdmitted {
            vault_id: command.vault_id.to_proto().into(),
            item_id: command.item_id.to_proto().into(),
            item_kind: command.admission.kind().to_proto(),
            variable_name,
        })))
    }
}

/// Releases a destroyed item (or one that never reached its stream) from the
/// vault, which frees its variable name and lets the vault close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseVaultItem {
    pub vault_id: VaultId,
    pub item_id: ItemId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReleaseVaultItemError {
    /// The item is not admitted, so a replayed release has nothing to do.
    #[error("item '{item_id}' is not admitted to agent vault '{vault_id}'")]
    ItemNotAdmitted { vault_id: VaultId, item_id: ItemId },
}

impl ReleaseVaultItemError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::ItemNotAdmitted { .. } => "ITEM_NOT_ADMITTED",
        }
    }
}

impl Decider for ReleaseVaultItem {
    type StreamId = VaultId;
    type State = VaultState;
    type Event = v1alpha1::AgentVaultEvent;
    type DecideError = ReleaseVaultItemError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.vault_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if !state.admits(&command.item_id) {
            return Err(ReleaseVaultItemError::ItemNotAdmitted {
                vault_id: command.vault_id.clone(),
                item_id: command.item_id.clone(),
            });
        }
        Ok(Decision::event(vault_event(v1alpha1::VaultItemReleased {
            vault_id: command.vault_id.to_proto().into(),
            item_id: command.item_id.to_proto().into(),
        })))
    }
}

/// Who closes a vault: the owner, or a project administrator of the custody
/// project. Administrator membership is answered by a service port; the decider
/// accepts the claim as evidence and applies the same close rule to both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closer {
    Owner(PrincipalId),
    ProjectAdministrator(PrincipalId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseAgentVault {
    pub vault_id: VaultId,
    pub closer: Closer,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CloseAgentVaultError {
    #[error("agent vault '{vault_id}' is not open")]
    VaultNotOpen { vault_id: VaultId },
    #[error("principal '{principal}' does not own agent vault '{vault_id}'")]
    NotOwner { vault_id: VaultId, principal: PrincipalId },
    #[error("agent vault '{vault_id}' still has {count} admitted items")]
    ItemsRemain { vault_id: VaultId, count: usize },
}

impl CloseAgentVaultError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::VaultNotOpen { .. } => "VAULT_NOT_OPEN",
            Self::NotOwner { .. } => "NOT_VAULT_OWNER",
            Self::ItemsRemain { .. } => "VAULT_HAS_ITEMS",
        }
    }
}

impl Decider for CloseAgentVault {
    type StreamId = VaultId;
    type State = VaultState;
    type Event = v1alpha1::AgentVaultEvent;
    type DecideError = CloseAgentVaultError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.vault_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let vault_id = command.vault_id.clone();
        if !state.is_open() {
            return Err(CloseAgentVaultError::VaultNotOpen { vault_id });
        }
        if let Closer::Owner(principal) = &command.closer
            && !state.is_owned_by(principal)
        {
            return Err(CloseAgentVaultError::NotOwner {
                vault_id,
                principal: principal.clone(),
            });
        }
        let count = state.admitted_count();
        if count > 0 {
            return Err(CloseAgentVaultError::ItemsRemain { vault_id, count });
        }
        Ok(Decision::event(vault_event(v1alpha1::AgentVaultClosed {
            vault_id: command.vault_id.to_proto().into(),
        })))
    }
}
