//! Grant-stream commands. A grant stream id is derived from item, agent and use
//! kind, so one live grant per combination is a stream rule.

use trogon_decider::{Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::agent_vault::v1alpha1;

use super::state::GrantState;
use crate::constants::COMMAND_SNAPSHOT_CADENCE;
use crate::domain::{AgentId, GrantId, ItemKind, UseKind};
use crate::evidence::GrantEvidence;

fn grant_event(
    payload: impl Into<trogonai_proto::agent_vault::VaultUseGrantEventCase>,
) -> v1alpha1::VaultUseGrantEvent {
    v1alpha1::VaultUseGrantEvent {
        event: Some(payload.into()),
    }
}

/// Lets `agent_id` use the evidenced item in `use_kind` fashion. The owner is the
/// only caller, which the evidence already proved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantVaultUse {
    grant_id: GrantId,
    evidence: GrantEvidence,
    agent_id: AgentId,
    use_kind: UseKind,
}

impl GrantVaultUse {
    pub fn new(evidence: GrantEvidence, agent_id: AgentId, use_kind: UseKind) -> Self {
        Self {
            grant_id: GrantId::for_use(evidence.item_id(), &agent_id, use_kind),
            evidence,
            agent_id,
            use_kind,
        }
    }

    pub fn grant_id(&self) -> &GrantId {
        &self.grant_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GrantVaultUseError {
    #[error("grant '{grant_id}' is already live")]
    AlreadyGranted { grant_id: GrantId },
    #[error("{use_kind} use does not fit a {item_kind} item")]
    UseKindMismatch {
        use_kind: &'static str,
        item_kind: &'static str,
    },
}

impl GrantVaultUseError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::AlreadyGranted { .. } => "GRANT_ALREADY_LIVE",
            Self::UseKindMismatch { .. } => "USE_KIND_MISMATCH",
        }
    }
}

impl Decider for GrantVaultUse {
    type StreamId = GrantId;
    type State = GrantState;
    type Event = v1alpha1::VaultUseGrantEvent;
    type DecideError = GrantVaultUseError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.grant_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let kind: ItemKind = command.evidence.kind();
        if kind.use_kind() != command.use_kind {
            return Err(GrantVaultUseError::UseKindMismatch {
                use_kind: command.use_kind.as_str(),
                item_kind: kind.as_str(),
            });
        }
        if state.is_live() {
            return Err(GrantVaultUseError::AlreadyGranted {
                grant_id: command.grant_id.clone(),
            });
        }
        Ok(Decision::event(grant_event(v1alpha1::VaultUseGranted {
            grant_id: command.grant_id.to_proto().into(),
            vault_id: command.evidence.vault_id().to_proto().into(),
            project_id: command.evidence.project_id().to_proto().into(),
            item_id: command.evidence.item_id().to_proto().into(),
            agent_id: command.agent_id.to_proto().into(),
            use_kind: command.use_kind.to_proto(),
            identity_version: Some(GrantId::IDENTITY_VERSION.into()),
        })))
    }
}

/// Revokes a live grant. Only the grant owner or a project administrator may; the
/// service checks that before issuing the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeVaultUseGrant {
    pub grant_id: GrantId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RevokeVaultUseGrantError {
    #[error("grant '{grant_id}' is not live")]
    NotLive { grant_id: GrantId },
}

impl RevokeVaultUseGrantError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NotLive { .. } => "GRANT_NOT_LIVE",
        }
    }
}

impl Decider for RevokeVaultUseGrant {
    type StreamId = GrantId;
    type State = GrantState;
    type Event = v1alpha1::VaultUseGrantEvent;
    type DecideError = RevokeVaultUseGrantError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.grant_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if !state.is_live() {
            return Err(RevokeVaultUseGrantError::NotLive {
                grant_id: command.grant_id.clone(),
            });
        }
        Ok(Decision::event(grant_event(v1alpha1::VaultUseGrantRevoked {
            grant_id: command.grant_id.to_proto().into(),
        })))
    }
}
