//! Evidence: what a cross-stream command carries so its decider can check a rule
//! that spans streams without reading them. Each value is built only from the
//! other streams' replayed state, so a command cannot claim an admission, a
//! grant or a live item it does not have. A processor re-checks at use time and
//! reports `item_unavailable` or `grant_revoked` when the world has moved on.

use crate::domain::{
    AgentId, ItemId, ItemKind, Origin, PrincipalId, ProjectId, UseKind, VariableName, VaultId, Website,
};
use crate::grant::GrantState;
use crate::item::ItemState;
use crate::vault::{Admission, VaultState};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvidenceError {
    #[error("agent vault is not open")]
    VaultNotOpen,
    #[error("principal '{principal}' does not own the agent vault")]
    NotOwner { principal: PrincipalId },
    #[error("the item has no stream yet")]
    ItemNotFound,
    #[error("item '{item_id}' is not admitted to the agent vault")]
    ItemNotAdmitted { item_id: ItemId },
    #[error("item '{item_id}' does not belong to the agent vault")]
    ItemNotInVault { item_id: ItemId },
    #[error("item '{item_id}' is not active")]
    ItemNotActive { item_id: ItemId },
    #[error("the vault use grant is not live")]
    GrantNotLive,
    #[error("the vault use grant is for another agent, item or use")]
    GrantMismatch,
}

impl EvidenceError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::VaultNotOpen => "VAULT_NOT_OPEN",
            Self::NotOwner { .. } => "NOT_VAULT_OWNER",
            Self::ItemNotFound => "ITEM_NOT_FOUND",
            Self::ItemNotAdmitted { .. } => "ITEM_NOT_ADMITTED",
            Self::ItemNotInVault { .. } => "ITEM_NOT_IN_VAULT",
            Self::ItemNotActive { .. } => "ITEM_NOT_ACTIVE",
            Self::GrantNotLive => "GRANT_NOT_LIVE",
            Self::GrantMismatch => "GRANT_MISMATCH",
        }
    }
}

/// The vault admitted this item, so its stream may be created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionEvidence {
    item: AdmittedItem,
    admission: Admission,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AdmittedItem {
    pub vault_id: VaultId,
    pub project_id: ProjectId,
    pub item_id: ItemId,
}

impl AdmissionEvidence {
    pub fn from_vault(vault: &VaultState, item_id: &ItemId) -> Result<Self, EvidenceError> {
        let (Some(vault_id), Some(project_id)) = (vault.vault_id(), vault.project_id()) else {
            return Err(EvidenceError::VaultNotOpen);
        };
        if !vault.is_open() {
            return Err(EvidenceError::VaultNotOpen);
        }
        let admission = vault.admission(item_id).ok_or_else(|| EvidenceError::ItemNotAdmitted {
            item_id: item_id.clone(),
        })?;
        Ok(Self {
            item: AdmittedItem {
                vault_id,
                project_id,
                item_id: item_id.clone(),
            },
            admission,
        })
    }

    pub(crate) fn into_admission(self) -> (AdmittedItem, Admission) {
        (self.item, self.admission)
    }

    pub fn vault_id(&self) -> &VaultId {
        &self.item.vault_id
    }

    pub fn project_id(&self) -> &ProjectId {
        &self.item.project_id
    }

    pub fn item_id(&self) -> &ItemId {
        &self.item.item_id
    }

    pub const fn kind(&self) -> ItemKind {
        self.admission.kind()
    }

    pub fn variable_name(&self) -> Option<&VariableName> {
        match &self.admission {
            Admission::EnvironmentSecret(name) => Some(name),
            _ => None,
        }
    }
}

/// The owner's vault is open and holds this active item, so a grant may be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantEvidence {
    vault_id: VaultId,
    project_id: ProjectId,
    item_id: ItemId,
    kind: ItemKind,
}

impl GrantEvidence {
    pub fn from_streams(vault: &VaultState, item: &ItemState, granter: &PrincipalId) -> Result<Self, EvidenceError> {
        let (Some(vault_id), Some(project_id)) = (vault.vault_id(), vault.project_id()) else {
            return Err(EvidenceError::VaultNotOpen);
        };
        if !vault.is_open() {
            return Err(EvidenceError::VaultNotOpen);
        }
        if !vault.is_owned_by(granter) {
            return Err(EvidenceError::NotOwner {
                principal: granter.clone(),
            });
        }
        let (Some(item_id), Some(kind)) = (item.item_id(), item.kind()) else {
            return Err(EvidenceError::ItemNotFound);
        };
        if !vault.admits(&item_id) {
            return Err(EvidenceError::ItemNotAdmitted { item_id });
        }
        if item.vault_id().as_ref() != Some(&vault_id) {
            return Err(EvidenceError::ItemNotInVault { item_id });
        }
        if !item.is_active() {
            return Err(EvidenceError::ItemNotActive { item_id });
        }
        Ok(Self {
            vault_id,
            project_id,
            item_id,
            kind,
        })
    }

    pub fn vault_id(&self) -> &VaultId {
        &self.vault_id
    }

    pub fn project_id(&self) -> &ProjectId {
        &self.project_id
    }

    pub fn item_id(&self) -> &ItemId {
        &self.item_id
    }

    pub const fn kind(&self) -> ItemKind {
        self.kind
    }
}

/// A live grant for this agent and use, on an active item in an open vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseEvidence {
    grant_id: crate::domain::GrantId,
    project_id: ProjectId,
    item_id: ItemId,
    agent_id: AgentId,
    use_kind: UseKind,
    login_origin: Option<Origin>,
}

impl UseEvidence {
    pub fn from_streams(
        vault: &VaultState,
        grant: &GrantState,
        item: &ItemState,
        agent: &AgentId,
        use_kind: UseKind,
    ) -> Result<Self, EvidenceError> {
        if !vault.is_open() {
            return Err(EvidenceError::VaultNotOpen);
        }
        if !grant.is_live() {
            return Err(EvidenceError::GrantNotLive);
        }
        let (Some(grant_id), Some(project_id), Some(item_id)) = (grant.grant_id(), grant.project_id(), grant.item_id())
        else {
            return Err(EvidenceError::GrantNotLive);
        };
        if grant.agent_id().as_ref() != Some(agent)
            || grant.use_kind() != Some(use_kind)
            || item.item_id().as_ref() != Some(&item_id)
        {
            return Err(EvidenceError::GrantMismatch);
        }
        if !item.is_active() {
            return Err(EvidenceError::ItemNotActive { item_id });
        }
        // A login is used on its own origin, `https://` and its first website,
        // the one a processor signs in to.
        let login_origin = (use_kind == UseKind::LoginSignIn)
            .then(|| item.websites.first())
            .flatten()
            .and_then(|raw| Website::parse(raw.clone()).ok())
            .map(|website| Origin::of_website(&website));
        Ok(Self {
            grant_id,
            project_id,
            item_id,
            agent_id: agent.clone(),
            use_kind,
            login_origin,
        })
    }

    pub fn grant_id(&self) -> &crate::domain::GrantId {
        &self.grant_id
    }

    pub fn project_id(&self) -> &ProjectId {
        &self.project_id
    }

    pub fn item_id(&self) -> &ItemId {
        &self.item_id
    }

    pub fn agent_id(&self) -> &AgentId {
        &self.agent_id
    }

    pub const fn use_kind(&self) -> UseKind {
        self.use_kind
    }

    /// The origin a login is used on; `None` for any other use.
    pub fn login_origin(&self) -> Option<&Origin> {
        self.login_origin.as_ref()
    }
}
